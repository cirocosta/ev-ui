//! Presentation timing: when a drawable really reached the screen.

use std::ptr::NonNull;

use block2::RcBlock;
use objc2::runtime::ProtocolObject;
use objc2_metal::MTLDrawable;

use super::host::media_time;
use crate::Time;

/// Calls `handler` once the drawable has been presented, with the time it
/// reached the screen in the timebase of `Host::now` (`presentedTime`), or
/// `None` if the system skipped the frame. The handler runs on a system
/// thread, so it must be `Send`; call this before the drawable is
/// presented. A toolkit uses it to measure input-to-photon latency, for
/// example against `Event::time()` of the input that the frame shows.
pub fn on_presented(
    drawable: &ProtocolObject<dyn MTLDrawable>,
    handler: impl Fn(Option<Time>) + Send + Sync + 'static,
) {
    let block = RcBlock::new(move |presented: NonNull<ProtocolObject<dyn MTLDrawable>>| {
        // SAFETY: Metal passes the drawable that is being presented, which
        // is alive for the duration of the call.
        let seconds = unsafe { presented.as_ref() }.presentedTime();
        handler((seconds > 0.0).then(|| media_time(seconds)));
    });
    // SAFETY: the block is a valid block that Metal copies, and it only
    // uses `Send + Sync` state.
    unsafe { drawable.addPresentedHandler(RcBlock::as_ptr(&block)) };
}
