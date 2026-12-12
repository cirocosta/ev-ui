# Independent pixel check for the first resized frame

In all eight draft and width combinations, the first frame on `1bceda78` matched every byte of the corrected frame on `d74c41b0`. The old first frame differed by 86,026 to 102,908 pixels. Later draws with the same viewport matched the corrected frame on both revisions.

The check used a scripted host, a 2x offscreen Metal target, the native probe's CoreText draft, and the same end-of-draft caret. Each case had a fully prewarmed 560 pt viewport. The script narrowed to 480 pt, widened to 560 pt, and requested three draws at each width with the caret on. Each draw went through the normal driver and an independent full-frame `Capture` readback. No native window or desktop pixel access was involved. This run was separate from the native timing measurements.

| Draft | Width, pt | Total pixels | Old first vs old corrected | Old corrected vs old held | New first vs old corrected | New first vs new held |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1k paragraphs | 480 | 702,432 | 89,527 | 0 | 0 | 0 |
| 1k paragraphs | 560 | 806,112 | 97,620 | 0 | 0 | 0 |
| 10k paragraphs | 480 | 702,432 | 89,828 | 0 | 0 | 0 |
| 10k paragraphs | 560 | 806,112 | 97,968 | 0 | 0 | 0 |
| 50k paragraphs | 480 | 702,432 | 86,026 | 0 | 0 | 0 |
| 50k paragraphs | 560 | 806,112 | 94,171 | 0 | 0 | 0 |
| 64 KiB paragraph | 480 | 702,432 | 96,106 | 0 | 0 | 0 |
| 64 KiB paragraph | 560 | 806,112 | 102,908 | 0 | 0 | 0 |

Counts measure pixels with at least one changed BGRA channel in the whole application image. The CSV contains full-image SHA256 digests for the old initial and corrected images and the new initial image. A case value of 1 identifies the single 64 KiB paragraph.

The old first and corrected images clearly differed. The corresponding 32 zero-time correction callbacks in the separate native run cannot be interpreted as proof that no visual correction was needed. [Metal reports a zero time for an unpresented or dropped drawable](https://developer.apple.com/documentation/metal/mtldrawable/presentedtime?language=objc). This check does not determine why a particular drawable lacked a positive presentation timestamp.

Revisions were `d74c41b06fb4622620cb301a40e72d769ef07e95` and `1bceda789a0f4a4b69c9eb596b0edde8b251ef46`.
