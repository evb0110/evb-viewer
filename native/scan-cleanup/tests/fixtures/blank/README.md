# Blank-page fixtures

`gray-flyleaf-0{1,2,3}-{150,360}dpi.png` are three consecutive, intentionally
blank gray flyleaves from a scanned book; they carry no printed matter,
rasterized by Poppler at the cleanup preview DPI (150) and the source/final DPI
(360).

The pairs preserve a production regression where illumination normalization
turned harmless low-contrast paper texture into unrelated black patterns. The
pattern differed by resolution, so preview and final output disagreed. Both
resolutions of every page must resolve to a clean white B&W page from the
raw-source blank-page evidence.
