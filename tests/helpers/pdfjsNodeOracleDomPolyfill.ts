// Test-only DOMMatrix stub for independent Node PDF.js reference/differential
// oracle tests. Production desktop search and OCR probes run on Rust
// `evb-pdf-page-ops.wasm` op54 and never import PDF.js or DOM polyfills.

if (typeof globalThis.DOMMatrix === 'undefined') {
    Object.defineProperty(globalThis, 'DOMMatrix', {
        value: class {
            preMultiplySelf() {
                return this;
            }
            multiply() {
                return this;
            }
            invertSelf() {
                return this;
            }
            inverse() {
                return this;
            }
            translate() {
                return this;
            }
            scale() {
                return this;
            }
        },
        configurable: true,
        writable: true,
    });
}
