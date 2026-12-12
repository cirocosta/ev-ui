# Static pixels after shrinking the drawable pool

Four 24-point markers surround a field whose color depends on the logical width. It is blue at 240 points, brown at 380 and green at 280. The probes never request an animation, force a presentation or ask for a frame from the app. The driver handles native resize events.

![Confirmed 280-point scene with the four corner markers](corners.png)

[Per-snapshot counters and receipt times](samples.csv) are relative to the return from the final size change. The screenshot time comes from the captured sample's presentation timestamp. The separate capture row records a host-side observation near 375 ms. All three 560 × 424 window PNGs (including the title bar) are identical, so this bundle stores one copy.

| revision | shown serials | backing at +101 ms | backing at +221 ms | sample after shrink |
|---|---|---|---|---:|
| 0b42a91b (no pool) | 4 → 5 → 6 | 560 × 360 | 560 × 360 | 388.172 ms |
| d7459e88 (reviewed) | 4 → 5 → 6 | 760 × 480 | 560 × 360 | 367.934 ms |
| 2e6dfbb4 (idle trim) | 4 → 5 → 6 | 760 × 480 | 560 × 360 | 371.941 ms |

1. Open one visible, nonactivating test window at scale 2. Establish a receipt on a 240 × 150 point scene after two setup resizes, 225 ms apart.
2. After 275 ms of idle, grow to 380 × 240. At 110 ms verify its receipt and shrink to 280 × 180.
3. Read the layer's drawable size and latest confirmed presentation again at about 100, 220, 375 and 950 ms. Capture only the test process's window with ScreenCaptureKit. Wait for the idle tail without generating input.

All three kept the same confirmation for serial 6 through the last observation. The sample includes the rounded window corners. No nearby desktop pixels are included.

A separate run from cold start dropped the first grow on all three revisions and displayed the final 280-point scene on serial 4. That run cannot prove both stages were visible. The grow receipt in the warmed test guards against that ambiguity. [Animated resize profiles](https://github.com/cirocosta/ev-ui/blob/1acbef247513241adb283d39d219c898ed57d9ea/resize-cadence/README.md) cover a different workload.

PNG SHA-256 `c453dff39fe450e0015fbc827cd2f983667e13d6e3dd4746bdc931f8ba9d57a5`.
