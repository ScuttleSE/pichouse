-- library.db schema for pichouse

CREATE TABLE IF NOT EXISTS library_folders (
    id       INTEGER PRIMARY KEY AUTOINCREMENT,
    path     TEXT NOT NULL UNIQUE,
    added_at INTEGER NOT NULL,
    -- Unix time when this root's first full scan completed. 0 until then.
    -- A photo counts as "new" only if it was added after this moment, so the
    -- initial import of an existing library never floods the New Files view.
    first_scan_done_at INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS folders (
    id    INTEGER PRIMARY KEY AUTOINCREMENT,
    path  TEXT NOT NULL UNIQUE,
    name  TEXT NOT NULL,
    mtime INTEGER NOT NULL,
    year  INTEGER NOT NULL
);

-- Every directory that the reconcile walk read, with its mtime in
-- nanoseconds. The next walk does not read a directory with the same mtime.
-- mtime_ns -1 forces a read on the next walk.
CREATE TABLE IF NOT EXISTS scan_dirs (
    path     TEXT PRIMARY KEY,
    mtime_ns INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS photos (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    folder_id   INTEGER NOT NULL REFERENCES folders(id) ON DELETE CASCADE,
    path        TEXT NOT NULL UNIQUE,
    filename    TEXT NOT NULL,
    size        INTEGER NOT NULL,
    mod_time    INTEGER NOT NULL,
    taken_at    INTEGER NOT NULL DEFAULT 0,
    width       INTEGER NOT NULL DEFAULT 0,
    height      INTEGER NOT NULL DEFAULT 0,
    hash        TEXT NOT NULL DEFAULT '',
    -- 64-bit perceptual hash (dHash) of the oriented image, stored as a signed
    -- INTEGER (bit-cast from u64). 0 means not yet computed. Used by the
    -- duplicate finder for near-duplicate matching.
    phash       INTEGER NOT NULL DEFAULT 0,
    thumb_ready INTEGER NOT NULL DEFAULT 0,
    orientation INTEGER NOT NULL DEFAULT 0,
    ai_status   INTEGER NOT NULL DEFAULT 0,
    -- Two-phase import state: 0=structured (cheap stat only), 1=enriching,
    -- 2=done (EXIF/dimensions/hash filled in).
    scan_state  INTEGER NOT NULL DEFAULT 0,
    -- 1 when the file is gone from disk but the row is kept (soft "missing")
    -- so tags/edits survive a temporary unmount, move, or delete.
    missing     INTEGER NOT NULL DEFAULT 0,
    -- Unix time when this photo row was first recorded in the library. Set on
    -- the Phase 1 structure insert. Used with the owning root's
    -- first_scan_done_at to decide whether the photo is "new".
    added_at    INTEGER NOT NULL DEFAULT 0,
    -- 1 when the user marks this photo unimportant. A skipped photo is excluded
    -- from every future face scan (human faces and stylised faces). Setting this
    -- also removes the photo from all face groups.
    skip_face_scan INTEGER NOT NULL DEFAULT 0,
    media_type INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS video_metadata (
    photo_id INTEGER PRIMARY KEY REFERENCES photos(id) ON DELETE CASCADE,
    duration_ms INTEGER, width INTEGER, height INTEGER, rotation_cw INTEGER,
    fps REAL, video_codec TEXT, audio_codec TEXT,
    failed INTEGER NOT NULL DEFAULT 0,
    -- The stash-box-compatible perceptual video hash (see
    -- playback/src/stashphash.rs), a signed INTEGER bit-cast from u64, the
    -- same convention as photos.phash. 0 means not yet computed. Filled in
    -- lazily, only for a video that reaches a Stash-match tie-break or the
    -- stashdb.org API fallback.
    stash_phash INTEGER NOT NULL DEFAULT 0
);

-- One matched Stash scene per video, from the "Stash metadata backfill"
-- milestone. Read-only enrichment: never merged into pichouse's own tags or
-- persons tables. performers/tags are JSON-encoded arrays of plain names.
-- source is 'stash_local' (Stash's own local SQLite file already matched
-- this scene to stashdb.org) or 'stashdb_api' (identified directly against
-- the live stashdb.org API). distance is NULL for an exact local
-- filename+size+duration match, else the Hamming distance of the phash
-- tie-break (local ambiguous match or API fallback).
CREATE TABLE IF NOT EXISTS stash_matches (
    photo_id INTEGER PRIMARY KEY REFERENCES photos(id) ON DELETE CASCADE,
    stash_scene_id TEXT NOT NULL,
    title TEXT,
    studio TEXT,
    release_date TEXT,
    performers TEXT NOT NULL DEFAULT '[]',
    tags TEXT NOT NULL DEFAULT '[]',
    source TEXT NOT NULL,
    distance INTEGER,
    matched_at INTEGER NOT NULL,
    fingerprint_duration_ms INTEGER,
    scene_duration_ms INTEGER,
    -- A `stashdb_api` match is probabilistic: 1 once the user accepts it
    -- in the review queue. A `stash_local` match never needs review (it
    -- is exact on filename+size+duration, or a clean phash tie-break),
    -- so this column is unused for it.
    confirmed INTEGER NOT NULL DEFAULT 0
);

-- Lets a re-run of the Stash local import skip a scene already matched
-- (see `Library::scene_already_matched`) without a table scan.
CREATE INDEX IF NOT EXISTS idx_stash_matches_scene_id ON stash_matches(stash_scene_id);

-- Keep only the latest online result. A local import does not count as a lookup.
CREATE TABLE IF NOT EXISTS stash_lookups (
    photo_id INTEGER PRIMARY KEY REFERENCES photos(id) ON DELETE CASCADE,
    checked_at INTEGER NOT NULL,
    result TEXT NOT NULL CHECK(result IN ('Matched', 'No match', 'Rejected', 'API error'))
);

-- A tie has no selected scene. Keep all choices until the user decides.
CREATE TABLE IF NOT EXISTS stash_candidates (
    photo_id INTEGER NOT NULL REFERENCES stash_lookups(photo_id) ON DELETE CASCADE,
    stash_scene_id TEXT NOT NULL,
    title TEXT,
    studio TEXT,
    release_date TEXT,
    performers TEXT NOT NULL,
    tags TEXT NOT NULL,
    distance INTEGER NOT NULL,
    fingerprint_duration_ms INTEGER NOT NULL,
    scene_duration_ms INTEGER,
    PRIMARY KEY (photo_id, stash_scene_id)
) WITHOUT ROWID;

CREATE TRIGGER IF NOT EXISTS stash_clear_candidates AFTER INSERT ON stash_matches
BEGIN
    DELETE FROM stash_candidates WHERE photo_id = NEW.photo_id;
END;

CREATE TRIGGER IF NOT EXISTS stash_lookup_matched AFTER INSERT ON stash_matches
WHEN NEW.source = 'stashdb_api'
BEGIN
    INSERT OR REPLACE INTO stash_lookups(photo_id, checked_at, result)
    VALUES(NEW.photo_id, NEW.matched_at, 'Matched');
END;

-- One file can have several independent errors. Level 2 requires a full stream check.
CREATE TABLE IF NOT EXISTS media_problems (
    photo_id INTEGER NOT NULL REFERENCES photos(id) ON DELETE CASCADE,
    kind INTEGER NOT NULL,
    level INTEGER NOT NULL,
    detail TEXT NOT NULL,
    PRIMARY KEY (photo_id, kind, level)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS media_checks (
    photo_id INTEGER PRIMARY KEY REFERENCES photos(id) ON DELETE CASCADE,
    level INTEGER NOT NULL
);

CREATE TRIGGER IF NOT EXISTS reset_media_checks AFTER UPDATE OF size, mod_time, path ON photos
WHEN NEW.size <> OLD.size OR NEW.mod_time <> OLD.mod_time OR NEW.path <> OLD.path
BEGIN
    DELETE FROM media_problems WHERE photo_id = NEW.id;
    DELETE FROM media_checks WHERE photo_id = NEW.id;
END;

CREATE TABLE IF NOT EXISTS video_positions (
    photo_id INTEGER PRIMARY KEY REFERENCES photos(id) ON DELETE CASCADE,
    poster_us INTEGER,
    resume_ms INTEGER
);

CREATE TRIGGER IF NOT EXISTS reset_video_positions AFTER UPDATE OF size, mod_time ON photos
WHEN NEW.size <> OLD.size OR NEW.mod_time <> OLD.mod_time
BEGIN
    DELETE FROM video_positions WHERE photo_id = NEW.id;
END;

-- Folder lookups. scan_state lets the "folder needs enrichment" check
-- read the index only.
CREATE INDEX IF NOT EXISTS idx_photos_folder_state ON photos(folder_id, scan_state);
-- idx_photos_scan_added (created in migrate) serves the scan_state filters.
-- Fast selection of recently added photos for the New Files view.
CREATE INDEX IF NOT EXISTS idx_photos_added_at ON photos(added_at);
-- Fast bucketing of byte-identical photos for the duplicate finder.
CREATE INDEX IF NOT EXISTS idx_photos_hash ON photos(hash);
-- The Stash metadata backfill looks up a candidate video by filename and
-- size for every scene in Stash's database (tens of thousands of lookups
-- per run); without this index each one is a full table scan.
CREATE INDEX IF NOT EXISTS idx_photos_filename_size ON photos(filename, size);

-- Per-folder count of unassigned faces for the sidebar badge. Triggers keep
-- the rows current (see `migrate_unassigned_faces` in library.rs). `n` is the
-- number of faces and stylised faces with no owner and ignored = 0, in
-- photos with missing = 0.
CREATE TABLE IF NOT EXISTS folder_unassigned_faces (
    folder_id INTEGER PRIMARY KEY,
    n         INTEGER NOT NULL DEFAULT 0
);

-- Per-folder face-scan counts for the sidebar badges. Triggers on `photos`
-- keep the rows current (see `migrate_face_stats` in library.rs). `total` is
-- the number of photos with missing = 0. `done` is the number of those photos
-- with face_status = 2 or style_face_status = 2.
CREATE TABLE IF NOT EXISTS folder_face_stats (
    folder_id INTEGER PRIMARY KEY,
    total     INTEGER NOT NULL DEFAULT 0,
    done      INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS scan_state (
    folder_id    INTEGER PRIMARY KEY REFERENCES folders(id) ON DELETE CASCADE,
    last_scanned INTEGER NOT NULL DEFAULT 0,
    status       TEXT NOT NULL DEFAULT 'pending'
);

-- Albums are a virtual organisation layer over folders. They do not affect
-- files on disk. An album may nest under a parent album (sub-albums).
CREATE TABLE IF NOT EXISTS albums (
    id        INTEGER PRIMARY KEY AUTOINCREMENT,
    name      TEXT NOT NULL,
    parent_id INTEGER REFERENCES albums(id) ON DELETE CASCADE,
    position  INTEGER NOT NULL DEFAULT 0,
    -- Face-recognition kind: 0 = inherit (root default Photo), 1 = Photo,
    -- 2 = Art. Controls which face method scans this album's photos.
    kind      INTEGER NOT NULL DEFAULT 0,
    -- 1 = squashed. The sidebar hides the children of the album. The grid
    -- shows the photos of the album and of all its sub-albums.
    squashed  INTEGER NOT NULL DEFAULT 0
);

-- Membership of a scanned folder in an album. A folder in no album is shown at
-- the Library root under "New folders". position gives the virtual order.
CREATE TABLE IF NOT EXISTS album_folders (
    album_id  INTEGER NOT NULL REFERENCES albums(id) ON DELETE CASCADE,
    folder_id INTEGER NOT NULL REFERENCES folders(id) ON DELETE CASCADE,
    position  INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (album_id, folder_id)
);

CREATE INDEX IF NOT EXISTS idx_album_folders_folder ON album_folders(folder_id);

-- Application settings as key/value pairs. All preferences other than the data
-- directory location live here.
CREATE TABLE IF NOT EXISTS settings (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

-- Tags are a global vocabulary of keywords. Names are case-insensitively
-- unique. Both AI-generated and user-created tags share this table.
CREATE TABLE IF NOT EXISTS tags (
    id   INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL UNIQUE COLLATE NOCASE
);

-- Association between a photo and a tag. source distinguishes AI (0) from
-- user (1) tags; confirmed marks an AI tag the user has approved.
CREATE TABLE IF NOT EXISTS photo_tags (
    photo_id   INTEGER NOT NULL REFERENCES photos(id) ON DELETE CASCADE,
    tag_id     INTEGER NOT NULL REFERENCES tags(id)   ON DELETE CASCADE,
    source     INTEGER NOT NULL DEFAULT 0,   -- 0=ai, 1=user
    confirmed  INTEGER NOT NULL DEFAULT 0,   -- user confirmed an AI tag
    created_at INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (photo_id, tag_id)
);

CREATE INDEX IF NOT EXISTS idx_phototags_tag ON photo_tags(tag_id);

-- Full-text index over the concatenated tag text per photo. rowid == photos.id.
-- Maintained explicitly by the tag write methods (contentless FTS5 table).
CREATE VIRTUAL TABLE IF NOT EXISTS photo_tags_fts
    USING fts5(tags, tokenize='unicode61');

-- Virtual albums group individual *photos* (not folders) drawn from anywhere in
-- the library. They may nest, a photo may belong to many, and membership mixes
-- manually pinned photos with rule-matched (smart) photos. They do not touch
-- files on disk.
CREATE TABLE IF NOT EXISTS virtual_albums (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    name       TEXT NOT NULL,
    parent_id  INTEGER REFERENCES virtual_albums(id) ON DELETE CASCADE,
    position   INTEGER NOT NULL DEFAULT 0,
    -- How multiple rules combine: 0 = AND (match every rule), 1 = OR (any rule).
    rule_match INTEGER NOT NULL DEFAULT 1
);

-- Manual membership and manual exclusions for a virtual album. kind = 0 pins a
-- photo (always included); kind = 1 excludes a photo the rules would otherwise
-- match (hide it).
CREATE TABLE IF NOT EXISTS virtual_album_photos (
    album_id  INTEGER NOT NULL REFERENCES virtual_albums(id) ON DELETE CASCADE,
    photo_id  INTEGER NOT NULL REFERENCES photos(id) ON DELETE CASCADE,
    position  INTEGER NOT NULL DEFAULT 0,
    kind      INTEGER NOT NULL DEFAULT 0,   -- 0 = pin, 1 = exclusion
    PRIMARY KEY (album_id, photo_id)
);

CREATE INDEX IF NOT EXISTS idx_vap_photo ON virtual_album_photos(photo_id);

-- Groups a subset of an album's rules so they combine with their own AND/OR
-- mode into a single term of the album's top-level rule_match. One level
-- only — a group cannot contain another group.
CREATE TABLE IF NOT EXISTS virtual_album_rule_groups (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    album_id   INTEGER NOT NULL REFERENCES virtual_albums(id) ON DELETE CASCADE,
    rule_match INTEGER NOT NULL DEFAULT 1   -- 0 = AND, 1 = OR
);

CREATE INDEX IF NOT EXISTS idx_varg_album ON virtual_album_rule_groups(album_id);

-- Structured rules that drive smart membership. field/op/value describe one
-- condition; a NULL group_id means the rule is a top-level term combined by
-- the owning album's rule_match, otherwise it's a member of that rule group.
--   field: 'tag' | 'date_from' | 'date_to' | 'filename' | 'path' | 'folder' | 'person' | 'character'
--   op:    'has' | 'gte' | 'lte' | 'contains' | 'eq'
CREATE TABLE IF NOT EXISTS virtual_album_rules (
    id       INTEGER PRIMARY KEY AUTOINCREMENT,
    album_id INTEGER NOT NULL REFERENCES virtual_albums(id) ON DELETE CASCADE,
    group_id INTEGER REFERENCES virtual_album_rule_groups(id) ON DELETE CASCADE,
    field    TEXT NOT NULL,
    op       TEXT NOT NULL,
    value    TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_var_album ON virtual_album_rules(album_id);
-- idx_var_group is created in migrate() instead of here: on a pre-existing
-- database this table exists without group_id until migrate() adds it, and
-- an index on that column can't be created before the column exists.

-- Non-destructive edits for a photo. One row per edited photo. Edits are never
-- written to the original file on disk; they are applied at view time and when
-- generating thumbnails. All values are integer-scaled so the row stays cheap
-- to compare and copy. A missing row means "no edits" (identity).
--   flip_h/flip_v : 0 or 1, applied after the stored photos.orientation rotate.
--   straighten_mdeg : arbitrary rotation in milli-degrees (1000 = 1 degree),
--                     positive = clockwise, followed by an auto-crop.
--   crop_*        : crop rectangle in per-mille of the post-orient/straighten
--                   image (0..1000). crop_w/h = 0 means "no crop".
--   brightness/contrast : -100..100, 0 = neutral. Applied after levels.
--   lv_<c>_black/white  : per-channel input range, 0..255.
--   lv_<c>_gamma_mille  : per-channel gamma * 1000 (1000 = 1.0).
--   edit_rev      : bumped on every change; forms part of the thumbnail cache
--                   key so edited thumbnails never collide with originals.
CREATE TABLE IF NOT EXISTS photo_edits (
    photo_id        INTEGER PRIMARY KEY REFERENCES photos(id) ON DELETE CASCADE,
    flip_h          INTEGER NOT NULL DEFAULT 0,
    flip_v          INTEGER NOT NULL DEFAULT 0,
    straighten_mdeg INTEGER NOT NULL DEFAULT 0,
    crop_x          INTEGER NOT NULL DEFAULT 0,
    crop_y          INTEGER NOT NULL DEFAULT 0,
    crop_w          INTEGER NOT NULL DEFAULT 0,
    crop_h          INTEGER NOT NULL DEFAULT 0,
    brightness      INTEGER NOT NULL DEFAULT 0,
    contrast        INTEGER NOT NULL DEFAULT 0,
    lv_r_black      INTEGER NOT NULL DEFAULT 0,
    lv_r_white      INTEGER NOT NULL DEFAULT 255,
    lv_r_gamma_mille INTEGER NOT NULL DEFAULT 1000,
    lv_g_black      INTEGER NOT NULL DEFAULT 0,
    lv_g_white      INTEGER NOT NULL DEFAULT 255,
    lv_g_gamma_mille INTEGER NOT NULL DEFAULT 1000,
    lv_b_black      INTEGER NOT NULL DEFAULT 0,
    lv_b_white      INTEGER NOT NULL DEFAULT 255,
    lv_b_gamma_mille INTEGER NOT NULL DEFAULT 1000,
    edit_rev        INTEGER NOT NULL DEFAULT 0
);

-- Saved, reusable color-levels presets. Independent of any photo. Used for
-- negative scans with known color casts. A preset stores only per-channel
-- black/white/gamma levels (the same fields as photo_edits lv_*).
CREATE TABLE IF NOT EXISTS level_presets (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    name       TEXT NOT NULL UNIQUE COLLATE NOCASE,
    lv_r_black INTEGER NOT NULL DEFAULT 0,
    lv_r_white INTEGER NOT NULL DEFAULT 255,
    lv_r_gamma_mille INTEGER NOT NULL DEFAULT 1000,
    lv_g_black INTEGER NOT NULL DEFAULT 0,
    lv_g_white INTEGER NOT NULL DEFAULT 255,
    lv_g_gamma_mille INTEGER NOT NULL DEFAULT 1000,
    lv_b_black INTEGER NOT NULL DEFAULT 0,
    lv_b_white INTEGER NOT NULL DEFAULT 255,
    lv_b_gamma_mille INTEGER NOT NULL DEFAULT 1000,
    created_at INTEGER NOT NULL DEFAULT 0
);

-- Immich servers the user connects to. Each server is a remote Immich instance
-- reached over HTTP with an API key. pichouse supports more than one server.
-- The API key is stored in plain text, the same way the AI host and port are.
CREATE TABLE IF NOT EXISTS immich_servers (
    id       INTEGER PRIMARY KEY AUTOINCREMENT,
    name     TEXT NOT NULL,
    base_url TEXT NOT NULL,
    api_key  TEXT NOT NULL DEFAULT '',
    added_at INTEGER NOT NULL DEFAULT 0
);

-- Links a local scanned folder to an album on an Immich server. When a folder
-- is linked, new photos scanned into it are uploaded to that album in the
-- background. A folder can link to at most one Immich album (folder_id is the
-- primary key).
CREATE TABLE IF NOT EXISTS immich_folder_links (
    folder_id       INTEGER PRIMARY KEY REFERENCES folders(id) ON DELETE CASCADE,
    server_id       INTEGER NOT NULL REFERENCES immich_servers(id) ON DELETE CASCADE,
    immich_album_id TEXT NOT NULL,
    created_at      INTEGER NOT NULL DEFAULT 0
);

-- A named person for facial recognition. A cluster of similar faces becomes a
-- person once the user names it. cover_face_id points at a representative face
-- for the person's icon (nullable until a face is chosen).
CREATE TABLE IF NOT EXISTS persons (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    name          TEXT NOT NULL,
    cover_face_id INTEGER,
    created_at    INTEGER NOT NULL DEFAULT 0
);

-- One detected face in one photo. The bounding box and the 5 landmark points
-- are in the coordinate space of the photo AFTER photos.orientation rotation
-- and BEFORE any non-destructive edit. The box is stored in per-mille of that
-- oriented image (0..1000), the same convention as photo_edits crop_*.
--   person_id  : the assigned person, or NULL when unassigned.
--   cluster_id : the automatic similarity cluster, or NULL before clustering.
--   landmarks  : 10 little-endian f32 values (x,y for 5 points), per-mille.
--   embedding  : embedding_dim little-endian f32 values (the face vector).
--   embedding_dim : the vector length, so a model change is detectable.
--   det_score  : detector confidence, 0..1 scaled to 0..1000.
--   confirmed  : 1 when the user approved the person assignment.
--   source     : 0 = detector, 1 = user (a hand-added face box, future use).
CREATE TABLE IF NOT EXISTS faces (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    photo_id      INTEGER NOT NULL REFERENCES photos(id) ON DELETE CASCADE,
    person_id     INTEGER REFERENCES persons(id) ON DELETE SET NULL,
    cluster_id    INTEGER,
    bbox_x        INTEGER NOT NULL DEFAULT 0,
    bbox_y        INTEGER NOT NULL DEFAULT 0,
    bbox_w        INTEGER NOT NULL DEFAULT 0,
    bbox_h        INTEGER NOT NULL DEFAULT 0,
    landmarks     BLOB,
    embedding     BLOB,
    embedding_dim INTEGER NOT NULL DEFAULT 0,
    det_score     INTEGER NOT NULL DEFAULT 0,
    confirmed     INTEGER NOT NULL DEFAULT 0,
    source        INTEGER NOT NULL DEFAULT 0,
    created_at    INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX IF NOT EXISTS idx_faces_photo ON faces(photo_id);
-- Composite indexes. They serve the owner and group lookups and the
-- "best face" sort by det_score with no temp sort.
CREATE INDEX IF NOT EXISTS idx_faces_person_score ON faces(person_id, det_score);
CREATE INDEX IF NOT EXISTS idx_faces_cluster_score ON faces(cluster_id, det_score);
-- Covers the per-person COUNT(DISTINCT photo_id) in persons().
CREATE INDEX IF NOT EXISTS idx_faces_person_photo ON faces(person_id, photo_id);

-- Per-photo face-scan state, mirroring the two-phase scan_state idea. A photo
-- with no row here has not had a detection pass. state: 0 = pending,
-- 1 = scanning, 2 = done.
CREATE TABLE IF NOT EXISTS face_scan (
    photo_id   INTEGER PRIMARY KEY REFERENCES photos(id) ON DELETE CASCADE,
    state      INTEGER NOT NULL DEFAULT 0,
    scanned_at INTEGER NOT NULL DEFAULT 0
);

-- A rejection: the user said this face is NOT this person. Clustering never
-- attaches a rejected face to that person's cluster again, so a correction
-- sticks across re-scans. A face can be rejected from several people.
CREATE TABLE IF NOT EXISTS face_rejections (
    face_id   INTEGER NOT NULL REFERENCES faces(id) ON DELETE CASCADE,
    person_id INTEGER NOT NULL REFERENCES persons(id) ON DELETE CASCADE,
    PRIMARY KEY (face_id, person_id)
);

CREATE INDEX IF NOT EXISTS idx_face_rejections_face ON face_rejections(face_id);

-- ---------------------------------------------------------------------------
-- Stylised faces (anime, cartoon, furry). A parallel system to the human face
-- tables above. It uses different models and a separate clustering pass. A
-- named group is a "character". The tables mirror persons/faces/face_scan/
-- face_rejections but hold no landmarks (the stylised embedder uses the box).
-- ---------------------------------------------------------------------------

-- A named stylised character. cover_face_id points at a representative face.
CREATE TABLE IF NOT EXISTS characters (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    name          TEXT NOT NULL,
    cover_face_id INTEGER,
    created_at    INTEGER NOT NULL DEFAULT 0
);

-- One detected stylised face in one photo. The bounding box is in per-mille of
-- the oriented image (0..1000), the same convention as faces.
--   character_id  : the assigned character, or NULL when unassigned.
--   cluster_id    : the automatic cluster, or NULL before clustering. -1 means
--                   HDBSCAN noise (an unclear or unmatched face).
--   embedding     : embedding_dim little-endian f32 values (768 for CCIP).
--   embedding_dim : the vector length, so a model change is detectable.
--   det_score     : detector confidence, 0..1 scaled to 0..1000.
--   confirmed     : 1 when the user approved the character assignment.
--   source        : 0 = detector, 1 = user.
CREATE TABLE IF NOT EXISTS style_faces (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    photo_id      INTEGER NOT NULL REFERENCES photos(id) ON DELETE CASCADE,
    character_id  INTEGER REFERENCES characters(id) ON DELETE SET NULL,
    cluster_id    INTEGER,
    bbox_x        INTEGER NOT NULL DEFAULT 0,
    bbox_y        INTEGER NOT NULL DEFAULT 0,
    bbox_w        INTEGER NOT NULL DEFAULT 0,
    bbox_h        INTEGER NOT NULL DEFAULT 0,
    embedding     BLOB,
    embedding_dim INTEGER NOT NULL DEFAULT 0,
    det_score     INTEGER NOT NULL DEFAULT 0,
    confirmed     INTEGER NOT NULL DEFAULT 0,
    source        INTEGER NOT NULL DEFAULT 0,
    created_at    INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX IF NOT EXISTS idx_style_faces_photo ON style_faces(photo_id);
CREATE INDEX IF NOT EXISTS idx_style_faces_character_score ON style_faces(character_id, det_score);
CREATE INDEX IF NOT EXISTS idx_style_faces_cluster_score ON style_faces(cluster_id, det_score);
-- Covers the per-character COUNT(DISTINCT photo_id) in characters().
CREATE INDEX IF NOT EXISTS idx_style_faces_character_photo ON style_faces(character_id, photo_id);

-- Per-photo stylised-face-scan state. state: 0 = pending, 1 = scanning,
-- 2 = done, 3 = error.
CREATE TABLE IF NOT EXISTS style_face_scan (
    photo_id   INTEGER PRIMARY KEY REFERENCES photos(id) ON DELETE CASCADE,
    state      INTEGER NOT NULL DEFAULT 0,
    scanned_at INTEGER NOT NULL DEFAULT 0
);

-- A rejection: the user said this stylised face is NOT this character.
CREATE TABLE IF NOT EXISTS style_face_rejections (
    face_id      INTEGER NOT NULL REFERENCES style_faces(id) ON DELETE CASCADE,
    character_id INTEGER NOT NULL REFERENCES characters(id) ON DELETE CASCADE,
    PRIMARY KEY (face_id, character_id)
);

CREATE INDEX IF NOT EXISTS idx_style_face_rejections_face ON style_face_rejections(face_id);

-- ---------------------------------------------------------------------------
-- Groups organise named people/characters into a nestable tree (e.g. "Disney",
-- "Furry"), separately from persons/characters themselves. A group may nest
-- under a parent group (sub-groups). Unlike album_folders, membership here is
-- NOT exclusive: a person/character may belong to any number of groups at
-- once, so add/remove operations never evict other memberships.
-- ---------------------------------------------------------------------------

CREATE TABLE IF NOT EXISTS person_groups (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    name          TEXT NOT NULL,
    parent_id     INTEGER REFERENCES person_groups(id) ON DELETE CASCADE,
    position      INTEGER NOT NULL DEFAULT 0,
    -- A representative face for the group's tile/icon, chosen by the user via
    -- "Set face as thumbnail" on a member's tile. NULL until chosen. Not a
    -- foreign key, matching persons.cover_face_id/characters.cover_face_id.
    cover_face_id INTEGER
);

CREATE TABLE IF NOT EXISTS person_group_members (
    group_id  INTEGER NOT NULL REFERENCES person_groups(id) ON DELETE CASCADE,
    person_id INTEGER NOT NULL REFERENCES persons(id) ON DELETE CASCADE,
    position  INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (group_id, person_id)
);

CREATE INDEX IF NOT EXISTS idx_person_group_members_person ON person_group_members(person_id);

-- Parallel group tree for stylised characters. Mirrors person_groups exactly.
CREATE TABLE IF NOT EXISTS character_groups (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    name          TEXT NOT NULL,
    parent_id     INTEGER REFERENCES character_groups(id) ON DELETE CASCADE,
    position      INTEGER NOT NULL DEFAULT 0,
    cover_face_id INTEGER
);

CREATE TABLE IF NOT EXISTS character_group_members (
    group_id     INTEGER NOT NULL REFERENCES character_groups(id) ON DELETE CASCADE,
    character_id INTEGER NOT NULL REFERENCES characters(id) ON DELETE CASCADE,
    position     INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (group_id, character_id)
);

CREATE INDEX IF NOT EXISTS idx_character_group_members_character ON character_group_members(character_id);

-- ---------------------------------------------------------------------------
-- Duplicate-finder bans. The user marked two photos as "not a duplicate" so the
-- duplicate finder never groups that pair again. The pair is stored normalised
-- (photo_a < photo_b). Either photo's deletion cascades the ban away.
-- ---------------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS dup_bans (
    photo_a  INTEGER NOT NULL REFERENCES photos(id) ON DELETE CASCADE,
    photo_b  INTEGER NOT NULL REFERENCES photos(id) ON DELETE CASCADE,
    banned_at INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (photo_a, photo_b)
);

CREATE INDEX IF NOT EXISTS idx_dup_bans_b ON dup_bans(photo_b);
