djvu-jb2 0.46.0 from crates.io, archive SHA-256
ed4561db1210a035873a30e18588ba45b02fa4c0ae3b2a0667f7184f74a7a6e7.
MIT, upstream matyushkin/djvu-rs c8e86c93214f9f10093c2c696945cfef0c9e500d.

There are three source changes: two limits of one stream and one record.

The record limit is in src/direct.rs, src/image.rs and src/dict.rs. Both 0.46
and 1.0.0-rc.3 stop every stream at 65,536 records, which refuses valid dense
400 DPI pages that DjVuLibre decodes. A page stream may now use 65,536 records
plus one per four page pixels. Comment octets draw on the budget of their
stream. A dictionary stream may use 1,048,576 records, because a shared
dictionary can hold more than 65,536 symbols. Remove the patch when upstream
raises both limits.

The symbol work limit is in src/direct.rs and src/image.rs. Upstream lets a page
refine 16 million pixels whatever its size, so a large text page made mostly of
refined shapes is refused although its size is allowed. A native page may now
refine as many pixels as it has, and at least as many as before. Dictionaries,
the encoder and wasm32 keep their limits.

Record 9 after the start of an image resets all number contexts. DjVuLibre
writes it once they pass 20,000 nodes, and without the reset such a dense page
cannot be decoded. Remove the patch when upstream does the same.
