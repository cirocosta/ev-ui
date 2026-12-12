# To-do on Linux X11

Signed merge `a5ff97ef0e9d99e44e86dd28d6f52c6618e1b04b` ran as the stock `todo_list` release example in a private aarch64 Xvfb display with Mesa llvmpipe. All text and input were synthetic.

[Watch the selection check](selection-a5ff97ef.mp4) or [open the GIF](selection-a5ff97ef.gif). Both files contain 124 full-window captures over 8.66 seconds. The captions below the window identify the injected keys. The MP4 scales the 420x300 window to twice its size. The GIF preserves the original window dimensions.

1. Super+A selected “Review notes”. The selection was pixel-identical after Super+C. SDL also emitted text for both shortcuts. The ordinary a and c presses then replaced the selection with “ac”. Enter submitted “action items” and a click completed it. This checks selection preservation. The Linux preview lacks system clipboard integration.
2. The app was suspended while X11 queued Pack, Enter, Walk, Enter, Next. Physical key transitions used the harness's 6 ms delay while the app remained stopped. [Two tasks and a draft](queued6/01-queued.png) became [three tasks](queued6/02-third-submission.png) after a separate Enter. The log confirms unmodified, non-repeated Enter events.
3. [Click](run/05-click.png), [Space](run/06-space.png), [scroll](run/09-scroll-down.png), [resize](run/11-resize.png), a second row and clean close also passed. The macOS check ran without the visible AppKit test.

An additional zero-delay xdotool run produced two modified Enter events, the second marked as a repeat. The draft stayed “PackWalkNext” until an ordinary Enter. The separate 6 ms control above verified the intended unmodified keys.
