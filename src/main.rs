mod model;
mod ui;
use appcore::prelude::*;
struct DiskUtilityApp {
    view: ui::DiskView,
}
impl App for DiskUtilityApp {
    type Body = ui::DiskView;
    fn new() -> Self {
        Self {
            view: ui::DiskView::new(),
        }
    }
    fn window(&self) -> WindowOptions {
        WindowOptions::new(self.view.window_title())
            .size_profile(appcore::viewkit::app::WindowProfile::SplitTable)
            .resizable(true)
    }
    fn body(&self, _: &ViewContext) -> Self::Body {
        self.view.clone()
    }
}
fn main() -> Result<(), ViewKitError> {
    run::<DiskUtilityApp>()
}
