djvu-jb2 0.46.0 from crates.io, archive SHA-256
ed4561db1210a035873a30e18588ba45b02fa4c0ae3b2a0667f7184f74a7a6e7.
MIT, upstream matyushkin/djvu-rs c8e86c93214f9f10093c2c696945cfef0c9e500d.

The only source change is the record limit in src/direct.rs, src/image.rs and
src/dict.rs. Both 0.46 and 1.0.0-rc.3 stop every stream at 65,536 records,
which refuses valid dense 400 DPI pages that DjVuLibre decodes. A page stream
may now use 65,536 records plus one per four page pixels. Comment octets draw
on the budget of their stream. A dictionary stream may use 1,048,576 records,
because a shared dictionary can hold more than 65,536 symbols. Remove the patch when upstream raises both limits.
