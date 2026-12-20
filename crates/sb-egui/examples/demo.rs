//! Runs the UI on sb-core's canned `DemoApp`: `cargo run -p sb-egui --example demo`.

use sb_core::event_channel;
use sb_core::fakes::DemoApp;

fn main() -> sb_egui::Result {
    let (_sink, _queue, wake) = event_channel();
    let options = sb_egui::Options {
        native: sb_egui::NativeOptions {
            viewport: egui::ViewportBuilder::default().with_inner_size([1100.0, 700.0]),
            ..Default::default()
        },
        theme: sb_egui::Theme::default(),
    };
    sb_egui::run(Box::new(DemoApp::new()), wake, options)
}
