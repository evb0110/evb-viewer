# EVB OCR

The public crate recognizes packed gray or RGB pages synchronously. It returns
lines in reading order with block and paragraph identifiers, pixel boxes,
baselines, orientation, word language, direction and confidence. Enabling
`Options::characters` adds symbols, boxes, confidences and LSTM alternatives.
The caller owns scheduling and model selection. No renderer or markup parser
is required.

Validate downloaded files against the pinned registry before passing them to
`Model::from_bytes` or `Model::from_path`. The reader expects trusted traineddata,
not arbitrary document bytes. Supply the models in recognition order, including
enabled sublanguages (Greek includes `grc`) and omitting excluded ones
(Serbian excludes `srp_latn`). Reuse a `Recognizer` for pages with the same
models and options. Its page-local language selection resets on every call.

```rust
use evb_ocr::{Image, Line, Model, Options, Recognizer};

fn read_page(image: Image, english: &[u8]) -> Result<Vec<Line>, String> {
    let model = Model::from_bytes("eng", english)?;
    Recognizer::new(vec![model], Options::default())?.recognize(image)
}
```

Balanced and poor-scan recipes set the legacy dictionary flags for non-RTL
languages. Like the production LSTM decoder, the network still reads the
traineddata's own system dictionary. Accurate leaves the flags at their model
defaults. Poor scans use Sauvola unless the grayscale input is already bilevel.

Use `Recognizer::recognize_page` for the shared document job. This returns
`Recognition { page, glyphs }` using the policy crate's page hierarchy, NFC
text, line-relative baselines and optional character runs. For dictionary
queries, `read_word_list` enumerates spellings in packed order. `read_lexicon`
returns a case-sensitive set for fusion only when the dictionary passes the
existing size and edge-count limits. Both use the same binary reader as the
recognizer.

## Verification

From the native workspace, run `cargo test -p evb-ocr` for the serialized weight
regressions. With the production models staged under
`resources/tesseract/tessdata`, run
`cargo test -p evb-ocr --release --features staged-models`. This verifies all
38 model loads and the same crop as the host parity integration test. A missing
file fails the staged run. For browser builds enable
`RUSTFLAGS="-C target-feature=+simd128"` on `wasm32-unknown-unknown`.

## Inference source

`../evb-ocr-inference/` is a reduced fork of [tesseroxide 0.1.0](https://github.com/cafercangundogdu/tesseroxide/tree/73fcacee1ab95792df9aa6c8bf56deaa6177908f),
crates.io archive SHA-256
`293c925d4c49f485b8457e3440c280a1e192fecdc155cc5fb8c38392a2e446e3`.
The original Apache-2.0 license and third-party attributions are retained in
`../evb-ocr-inference/LICENSE`, `../evb-ocr-inference/NOTICE` and `../evb-ocr-inference/licenses`. The upstream notice covers the
full distribution, including components omitted here.

EVB keeps the model, layout, inference and result code. It omits upstream CLI,
file codecs, output renderers, development fixtures, profiling and thread pool.
Changes include the legacy float32 inference matrix reader, configurable
word-spacing thresholds, libc++ layout ordering on every target, single-lane
batching and WASM SIMD128 matrix and activation kernels. The fork has no
external crate dependencies. It is built as a path dependency so workspace
lint and release settings distinguish application code from imported code.
