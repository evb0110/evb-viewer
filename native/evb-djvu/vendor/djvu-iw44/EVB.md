djvu-iw44 0.46.0 from crates.io, archive SHA-256
861c3bfe9d3a57784b7afd647e3f471c1a3a6bdfc6d6c567f26c26d0ded4ea0b.
MIT, upstream matyushkin/djvu-rs c8e86c93214f9f10093c2c696945cfef0c9e500d.

The only source change is the grayscale plane admission check in src/image.rs.
Both 0.46 and 1.0.0-rc.3 refuse the 10000 by 8001 grayscale fixture before
a caller can request Gray8. Color planes have the same limit as gray
ones, except in the browser. Retain the upstream pixmap limit.
Remove the patch when upstream supports a caller-specified plane limit.
