//! Drag payloads shared by the grid and the sidebar.

use gpui_kit::*;

/// Photos dragged from the grid.
#[derive(Clone)]
pub struct DraggedPhotos {
    pub ids: Vec<i64>,
}

impl Render for DraggedPhotos {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let n = self.ids.len();
        div()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(rgb(0x2f4f7f))
            .text_color(rgb(0xffffff))
            .text_sm()
            .child(if n == 1 { "1 photo".to_string() } else { format!("{n} photos") })
    }
}
