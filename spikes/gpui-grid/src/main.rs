//! GPUI spike for pichouse.
//!
//! It shows the album tree and the thumbnail grid from a real pichouse
//! library. It opens the databases read-only. It does not write to them.
//! It does not make new thumbnails. A photo with no cached thumbnail shows
//! a grey cell.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::prelude::*;
use gpui_kit::*;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use smallvec::SmallVec;

const SIDEBAR_W: f32 = 280.0;
const ROW_H: f32 = 24.0;
const MAX_IMAGES: usize = 3000;
const BATCH: usize = 24;
const MAX_IN_FLIGHT: usize = 4;

struct Args {
    data_dir: PathBuf,
    size: Option<i32>,
}

fn parse_args() -> Args {
    let mut data_dir: Option<PathBuf> = None;
    let mut profile: Option<String> = None;
    let mut size = None;
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--data-dir" => data_dir = it.next().map(PathBuf::from),
            "--profile" => profile = it.next(),
            "--size" => size = it.next().and_then(|s| s.parse().ok()),
            "-h" | "--help" => {
                eprintln!(
                    "usage: pichouse-gpui-spike [--data-dir DIR] [--profile NAME] [--size N]\n\
                     DIR defaults to ~/.local/share/pichouse.\n\
                     N is the thumbnail size (thumbs-N.db). The default is the largest file."
                );
                std::process::exit(0);
            }
            _ => {
                eprintln!("unknown argument: {a}");
                std::process::exit(2);
            }
        }
    }
    let mut dir = data_dir.unwrap_or_else(|| {
        dirs::data_dir()
            .expect("no XDG data dir")
            .join("pichouse")
    });
    if let Some(p) = profile {
        dir = dir.join("profiles").join(p);
    }
    Args { data_dir: dir, size }
}

fn open_ro(path: &std::path::Path) -> rusqlite::Result<Connection> {
    let c = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    c.execute_batch("PRAGMA busy_timeout=5000; PRAGMA mmap_size=268435456;")?;
    Ok(c)
}

fn pick_thumb_db(dir: &std::path::Path, size: Option<i32>) -> Option<(i32, PathBuf)> {
    if let Some(s) = size {
        let p = dir.join(format!("thumbs-{s}.db"));
        return p.exists().then_some((s, p));
    }
    let mut best: Option<(i32, PathBuf)> = None;
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if let Some(n) = name
            .strip_prefix("thumbs-")
            .and_then(|r| r.strip_suffix(".db"))
            .and_then(|n| n.parse::<i32>().ok())
        {
            if best.as_ref().map_or(true, |(b, _)| n > *b) {
                best = Some((n, e.path()));
            }
        }
    }
    best
}

#[derive(Clone)]
struct Album {
    id: i64,
    name: String,
    parent: Option<i64>,
}

#[derive(Clone)]
struct Photo {
    hash: String,
    #[allow(dead_code)]
    filename: String,
}

struct TreeRow {
    id: i64,
    depth: usize,
    name: String,
    has_children: bool,
}

const ALL_PHOTOS: i64 = -1;

struct Spike {
    lib: Connection,
    thumb_path: Option<PathBuf>,
    albums: Vec<Album>,
    children: HashMap<Option<i64>, Vec<i64>>,
    expanded: HashSet<i64>,
    rows: Vec<TreeRow>,
    selected: i64,
    photos: Arc<Vec<Photo>>,
    cell: f32,
    images: HashMap<String, Arc<RenderImage>>,
    lru: VecDeque<String>,
    missing: HashSet<String>,
    want: Vec<String>,
    in_flight: HashSet<String>,
    tasks: usize,
    grid_scroll: UniformListScrollHandle,
    tree_scroll: UniformListScrollHandle,
    load_ms: u128,
    last_frame: Option<Instant>,
    frames: Vec<f32>,
    stats_at: Instant,
    stats_text: SharedString,
}

impl Spike {
    fn new(args: &Args) -> Self {
        let lib_path = args.data_dir.join("library.db");
        let lib = open_ro(&lib_path)
            .unwrap_or_else(|e| panic!("cannot open {}: {e}", lib_path.display()));
        let thumb = pick_thumb_db(&args.data_dir, args.size);
        match &thumb {
            Some((s, p)) => eprintln!("thumbnails: size {s}, {}", p.display()),
            None => eprintln!("thumbnails: no thumbs-N.db found, cells stay grey"),
        }
        let mut albums = Vec::new();
        {
            let mut st = lib
                .prepare("SELECT id, name, parent_id FROM albums ORDER BY position, name")
                .unwrap();
            let it = st
                .query_map([], |r| {
                    Ok(Album {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        parent: r.get(2)?,
                    })
                })
                .unwrap();
            albums.extend(it.flatten());
        }
        let mut children: HashMap<Option<i64>, Vec<i64>> = HashMap::new();
        for a in &albums {
            children.entry(a.parent).or_default().push(a.id);
        }
        let mut s = Spike {
            lib,
            thumb_path: thumb.map(|t| t.1),
            albums,
            children,
            expanded: HashSet::new(),
            rows: Vec::new(),
            selected: ALL_PHOTOS,
            photos: Arc::new(Vec::new()),
            cell: 160.0,
            images: HashMap::new(),
            lru: VecDeque::new(),
            missing: HashSet::new(),
            want: Vec::new(),
            in_flight: HashSet::new(),
            tasks: 0,
            grid_scroll: UniformListScrollHandle::new(),
            tree_scroll: UniformListScrollHandle::new(),
            load_ms: 0,
            last_frame: None,
            frames: Vec::new(),
            stats_at: Instant::now(),
            stats_text: "".into(),
        };
        s.rebuild_rows();
        s.load_photos();
        s
    }

    fn rebuild_rows(&mut self) {
        let by_id: HashMap<i64, &Album> = self.albums.iter().map(|a| (a.id, a)).collect();
        let mut rows = vec![TreeRow {
            id: ALL_PHOTOS,
            depth: 0,
            name: "All photos".into(),
            has_children: false,
        }];
        fn walk(
            parent: Option<i64>,
            depth: usize,
            children: &HashMap<Option<i64>, Vec<i64>>,
            by_id: &HashMap<i64, &Album>,
            expanded: &HashSet<i64>,
            rows: &mut Vec<TreeRow>,
        ) {
            let Some(kids) = children.get(&parent) else { return };
            for id in kids {
                let Some(a) = by_id.get(id) else { continue };
                let has_children = children.get(&Some(*id)).is_some_and(|k| !k.is_empty());
                rows.push(TreeRow {
                    id: *id,
                    depth,
                    name: a.name.clone(),
                    has_children,
                });
                if has_children && expanded.contains(id) {
                    walk(Some(*id), depth + 1, children, by_id, expanded, rows);
                }
            }
        }
        walk(None, 0, &self.children, &by_id, &self.expanded, &mut rows);
        self.rows = rows;
    }

    fn load_photos(&mut self) {
        let t = Instant::now();
        let base = "SELECT p.hash, p.filename FROM photos p";
        let order = " ORDER BY p.taken_at, p.filename";
        let sql = if self.selected == ALL_PHOTOS {
            format!("{base}{order}")
        } else {
            format!(
                "WITH RECURSIVE tree(id) AS (SELECT ?1 UNION ALL \
                 SELECT a.id FROM albums a JOIN tree t ON a.parent_id = t.id) \
                 {base} WHERE p.folder_id IN (SELECT af.folder_id FROM album_folders af \
                 WHERE af.album_id IN (SELECT id FROM tree)){order}"
            )
        };
        let mut st = self.lib.prepare(&sql).unwrap();
        let map = |r: &rusqlite::Row| {
            Ok(Photo {
                hash: r.get(0)?,
                filename: r.get(1)?,
            })
        };
        let photos: Vec<Photo> = if self.selected == ALL_PHOTOS {
            st.query_map([], map).unwrap().flatten().collect()
        } else {
            st.query_map([self.selected], map).unwrap().flatten().collect()
        };
        self.load_ms = t.elapsed().as_millis();
        self.photos = Arc::new(photos);
        self.want.clear();
        self.grid_scroll.scroll_to_item(0, ScrollStrategy::Top);
    }

    fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(ix) else { return };
        let id = row.id;
        if row.has_children {
            if !self.expanded.insert(id) {
                self.expanded.remove(&id);
            }
            self.rebuild_rows();
        }
        if id != self.selected {
            self.selected = id;
            self.load_photos();
        }
        cx.notify();
    }

    fn columns(&self, window: &Window) -> usize {
        let w = f32::from(window.viewport_size().width) - SIDEBAR_W - 16.0;
        ((w / self.cell).floor() as usize).max(1)
    }

    fn note_frame(&mut self) {
        let now = Instant::now();
        if let Some(prev) = self.last_frame {
            let dt = now.duration_since(prev);
            if dt < Duration::from_millis(250) {
                self.frames.push(dt.as_secs_f32() * 1000.0);
            }
        }
        self.last_frame = Some(now);
        if self.stats_at.elapsed() >= Duration::from_secs(1) && !self.frames.is_empty() {
            let n = self.frames.len() as f32;
            let avg = self.frames.iter().sum::<f32>() / n;
            let max = self.frames.iter().cloned().fold(0.0, f32::max);
            let slow = self.frames.iter().filter(|f| **f > 20.0).count();
            let text = format!(
                "scroll frames: {} | avg {:.1} ms ({:.0} fps) | max {:.1} ms | over 20 ms: {}",
                self.frames.len(),
                avg,
                1000.0 / avg,
                max,
                slow
            );
            eprintln!("{text}");
            self.stats_text = text.into();
            self.frames.clear();
            self.stats_at = Instant::now();
        }
    }

    fn touch(&mut self, hash: &str) {
        if let Some(pos) = self.lru.iter().rposition(|h| h == hash) {
            if pos + 64 < self.lru.len() {
                self.lru.remove(pos);
                self.lru.push_back(hash.to_string());
            }
        }
    }

    fn evict(&mut self, visible: &HashSet<&str>, window: &mut Window, cx: &mut Context<Self>) {
        let mut guard = self.lru.len();
        while self.images.len() > MAX_IMAGES && guard > 0 {
            guard -= 1;
            let Some(h) = self.lru.pop_front() else { break };
            if visible.contains(h.as_str()) {
                self.lru.push_back(h);
                continue;
            }
            if let Some(img) = self.images.remove(&h) {
                cx.drop_image(img, Some(window));
            }
        }
    }

    fn pump(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.thumb_path.clone() else { return };
        while self.tasks < MAX_IN_FLIGHT && !self.want.is_empty() {
            let n = self.want.len().min(BATCH);
            let batch: Vec<String> = self.want.drain(..n).collect();
            for h in &batch {
                self.in_flight.insert(h.clone());
            }
            self.tasks += 1;
            let path = path.clone();
            let work = cx.background_executor().spawn(async move { load_batch(&path, batch) });
            cx.spawn(async move |this, cx| {
                let results = work.await;
                let _ = this.update(cx, |this, cx| {
                    this.tasks -= 1;
                    for (h, img) in results {
                        this.in_flight.remove(&h);
                        match img {
                            Some(img) => {
                                this.lru.push_back(h.clone());
                                this.images.insert(h, img);
                            }
                            None => {
                                this.missing.insert(h);
                            }
                        }
                    }
                    this.pump(cx);
                    cx.notify();
                });
            })
            .detach();
        }
    }

    fn grid_rows(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        self.note_frame();
        let cols = self.columns(window);
        let photos = self.photos.clone();
        let start = range.start * cols;
        let end = (range.end * cols).min(photos.len());
        // Ask for the visible cells first, then one screen ahead and behind.
        let ahead = (range.end - range.start) * cols;
        let pre_start = start.saturating_sub(ahead);
        let pre_end = (end + ahead).min(photos.len());
        let mut want = Vec::new();
        for i in (start..end).chain(end..pre_end).chain(pre_start..start) {
            let h = &photos[i].hash;
            if h.is_empty()
                || self.images.contains_key(h)
                || self.missing.contains(h)
                || self.in_flight.contains(h)
            {
                continue;
            }
            want.push(h.clone());
        }
        self.want = want;
        for i in start..end {
            let h = photos[i].hash.clone();
            if self.images.contains_key(&h) {
                self.touch(&h);
            }
        }
        let visible: HashSet<&str> = photos[pre_start..pre_end]
            .iter()
            .map(|p| p.hash.as_str())
            .collect();
        self.evict(&visible, window, cx);
        self.pump(cx);

        let cell = px(self.cell);
        let mut out = Vec::with_capacity(range.len());
        for row in range {
            let mut r = div().flex().flex_row().h(cell).gap_0();
            for c in 0..cols {
                let i = row * cols + c;
                if i >= photos.len() {
                    break;
                }
                let p = &photos[i];
                let inner = div()
                    .size_full()
                    .rounded_md()
                    .overflow_hidden()
                    .bg(rgb(0x2a2a2e));
                let inner = match self.images.get(&p.hash) {
                    Some(image) => inner.child(
                        img(image.clone())
                            .size_full()
                            .object_fit(ObjectFit::Cover),
                    ),
                    None => inner,
                };
                r = r.child(
                    div()
                        .id(i)
                        .size(cell)
                        .p(px(3.0))
                        .child(inner),
                );
            }
            out.push(r.into_any_element());
        }
        out
    }

    fn tree_rows(
        &mut self,
        range: Range<usize>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        range
            .map(|ix| {
                let row = &self.rows[ix];
                let arrow = if !row.has_children {
                    "  "
                } else if self.expanded.contains(&row.id) {
                    "▾ "
                } else {
                    "▸ "
                };
                let sel = row.id == self.selected;
                div()
                    .id(("tree", ix))
                    .h(px(ROW_H))
                    .w_full()
                    .flex()
                    .items_center()
                    .pl(px(8.0 + row.depth as f32 * 14.0))
                    .text_sm()
                    .text_color(rgb(0xdddddd))
                    .when(sel, |d| d.bg(rgb(0x3a4a6a)))
                    .hover(|d| d.bg(rgb(0x33333a)))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| this.select(ix, cx)))
                    .child(format!("{arrow}{}", row.name))
                    .into_any_element()
            })
            .collect()
    }
}

fn load_batch(path: &std::path::Path, hashes: Vec<String>) -> Vec<(String, Option<Arc<RenderImage>>)> {
    let conn = match open_ro(path) {
        Ok(c) => c,
        Err(_) => return hashes.into_iter().map(|h| (h, None)).collect(),
    };
    let mut st = conn
        .prepare_cached("SELECT jpeg FROM thumbnails WHERE photo_hash = ?1")
        .unwrap();
    hashes
        .into_iter()
        .map(|h| {
            let blob: Option<Vec<u8>> = st.query_row([&h], |r| r.get(0)).optional().ok().flatten();
            let img = blob.and_then(|b| decode(&b));
            (h, img)
        })
        .collect()
}

fn decode(bytes: &[u8]) -> Option<Arc<RenderImage>> {
    let mut rgba = image::load_from_memory(bytes).ok()?.into_rgba8();
    for px in rgba.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    let frames: SmallVec<[image::Frame; 1]> = SmallVec::from_elem(image::Frame::new(rgba), 1);
    Some(Arc::new(RenderImage::new(frames)))
}

impl Render for Spike {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let cols = self.columns(window);
        let n = self.photos.len();
        let grid_rows = n.div_ceil(cols);
        let status = format!(
            "{} photos | {} cols | cell {} px | query {} ms | cached {} | {}",
            n,
            cols,
            self.cell as i32,
            self.load_ms,
            self.images.len(),
            self.stats_text
        );
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0x1c1c1f))
            .text_color(rgb(0xdddddd))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .p_2()
                    .items_center()
                    .border_b_1()
                    .border_color(rgb(0x333333))
                    .child("pichouse GPUI spike")
                    .child(
                        div()
                            .id("smaller")
                            .px_2()
                            .bg(rgb(0x333338))
                            .rounded_sm()
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.cell = (this.cell - 20.0).max(60.0);
                                cx.notify();
                            }))
                            .child("−"),
                    )
                    .child(
                        div()
                            .id("bigger")
                            .px_2()
                            .bg(rgb(0x333338))
                            .rounded_sm()
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.cell = (this.cell + 20.0).min(400.0);
                                cx.notify();
                            }))
                            .child("+"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .w(px(SIDEBAR_W))
                            .h_full()
                            .border_r_1()
                            .border_color(rgb(0x333333))
                            .child(
                                uniform_list("tree", self.rows.len(), cx.processor(Self::tree_rows))
                                    .track_scroll(&self.tree_scroll)
                                    .size_full(),
                            ),
                    )
                    .child(
                        div().flex_1().h_full().p_2().child(
                            uniform_list("grid", grid_rows, cx.processor(Self::grid_rows))
                                .track_scroll(&self.grid_scroll)
                                .size_full(),
                        ),
                    ),
            )
            .child(
                div()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .border_t_1()
                    .border_color(rgb(0x333333))
                    .child(status),
            )
    }
}

fn main() {
    let args = parse_args();
    gpui_kit::application().run(move |cx| {
        gpui_kit::init(cx);
        let bounds = Bounds::centered(None, size(px(1400.0), px(900.0)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            ..Default::default()
        };
        gpui_kit::open_window(options, cx, move |_, cx| cx.new(|_| Spike::new(&args)))
            .detach_and_log_err(cx);
    });
}
