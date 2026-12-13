# Changelog

## 0.6.0 (2026-12-13)

**Behavior change.** `word_segmentation` now corrects spelling as it inserts spaces.
For example, `word_segmentation("hellowrold", 1)` can return `hello world` when
both words are in the dictionary. The distance sum includes the spelling edit
and the inserted space. Pass `0` to preserve spelling while segmenting.

### Changes from [#30](https://github.com/reneklacan/symspell/pull/30)

- Rank equally close suggestions by descending frequency and accumulate duplicate
  dictionary counts before applying the frequency threshold.
- Fix compound join scoring, single-word counts and overflow on long inputs.
- Handle empty segmentation input, existing spaces and multibyte characters
  consistently. Reject invalid builder settings and handle malformed dictionary
  rows and read errors without panicking.
- Preserve large word counts in JavaScript. Report invalid arguments, malformed
  rows and counts outside the JavaScript safe integer range as errors.
- Reduce dictionary memory use by sharing words across the index. Speed up
  lookup and segmentation by skipping unnecessary distance calculations and
  reconstructing the final sentence once.
- Update Serde and wasm-bindgen, add Node.js coverage alongside Firefox and
  retain Rust 1.85 support.
