# ev-fonts

IBM Plex Sans and Mono for [EV UI](https://github.com/cirocosta/ev-ui). The Linux preview uses these faces for text rendering.

`include_bytes!` embeds the TrueType files. Each `Font` pairs static bytes with a family, weight and italic flag. No file I/O or font discovery at runtime.

The Rust code uses the MIT license. The IBM Plex files use the [SIL Open Font License 1.1](https://github.com/cirocosta/ev-ui/blob/main/crates/ev-fonts/fonts/OFL.txt).
