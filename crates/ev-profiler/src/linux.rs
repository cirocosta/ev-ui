//! The viewer replays recorded data. Live measurement requires the
//! session wrapper around the driver, which the X11 launcher owns.
use ev_ui::{Theme, WindowConfig};

use crate::{Profiler, window_options};

#[allow(unsafe_code)]
pub fn open(load: impl FnOnce(&mut Profiler) + 'static) -> Result<(), String> {
    let config = WindowConfig {
        options: window_options(),
        ..WindowConfig::default()
    };
    // SAFETY: the CLI opens one viewer on the initial thread. Importers
    // do not use Xlib or SDL. The launcher owns video until it returns.
    unsafe {
        config.run(
            |cx| {
                let mut app = Profiler::new(cx.shaper.clone(), cx.atlas.clone(), 1);
                load(&mut app);
                app
            },
            |cx| Theme::dark(&*cx.shaper),
        )
    }
}
