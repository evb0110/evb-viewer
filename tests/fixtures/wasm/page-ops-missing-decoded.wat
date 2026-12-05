;; Regenerate with WABT 1.0.39: wat2wasm page-ops-missing-decoded.wat -o page-ops-missing-decoded.wasm
;; A minimal PageOps file dispatcher with the production export names and kinds.
;; Operation 49 (extractMrcDecodedFile) falls through to the unknown-operation error.
(module
  (memory (export "memory") 1)
  (global (export "__data_end") i32 (i32.const 266))
  (global (export "__heap_base") i32 (i32.const 1024))
  (global $errorPtr (mut i32) (i32.const 0))
  (global $errorLen (mut i32) (i32.const 0))

  ;; JSON response kind 5, payload length 2.
  (data (i32.const 256) "\05\00\00\00\02\00\00\00{}")
  (data (i32.const 16) "{\22code\22:\22invalid-request\22,\22message\22:\22extract-mrc-layer requires one source\22}")
  (data (i32.const 128) "{\22code\22:\22invalid-request\22,\22message\22:\22unsupported file operation\22}")

  (func (export "evb_wasm_request_allocation_abi_version") (result i32) (i32.const 1))
  (func (export "evb_pdf_page_ops_alloc") (param i32) (result i32) (i32.const 1024))
  (func (export "evb_pdf_page_ops_free") (param i32 i32))
  (func (export "evb_pdf_page_ops_output_ptr") (result i32) (i32.const 256))
  (func (export "evb_pdf_page_ops_output_len") (result i32) (i32.const 10))
  (func (export "evb_pdf_page_ops_error_ptr") (result i32) (global.get $errorPtr))
  (func (export "evb_pdf_page_ops_error_len") (result i32) (global.get $errorLen))
  (func (export "evb_pdf_page_ops_append_admission") (param i32 i32) (result i32) (i32.const 1))
  (func (export "__getrandom_v03_custom") (param i32 i32) (result i32) (i32.const 1))

  (func $growTo (param $pages i32)
    (if (i32.lt_u (memory.size) (local.get $pages))
      (then
        (if (i32.eq (memory.grow (i32.sub (local.get $pages) (memory.size))) (i32.const -1))
          (then unreachable)))))

  (func (export "evb_pdf_page_ops_run") (param $request i32) (param i32) (result i32)
    (local $session i32)
    (local $operation i32)
    (local.set $operation (i32.load offset=8 (local.get $request)))
    (if (i32.eq (local.get $operation) (i32.const 46))
      (then
        ;; The inspect operation carries its session ID in afterPage. IDs 2 and
        ;; 3 grow to 192 and 320 MiB. ID 4 grows to 320 MiB and traps.
        (local.set $session (i32.load offset=16 (local.get $request)))
        (if (i32.eq (local.get $session) (i32.const 2))
          (then (call $growTo (i32.const 3072))))
        (if (i32.eq (local.get $session) (i32.const 3))
          (then (call $growTo (i32.const 5120))))
        (if (i32.eq (local.get $session) (i32.const 4))
          (then (call $growTo (i32.const 5120)) unreachable))
        (return (i32.const 0))))
    (if (i32.eq (local.get $operation) (i32.const 47))
      (then
        (global.set $errorPtr (i32.const 16))
        (global.set $errorLen (i32.const 76))
        (return (i32.const 1))))
    (global.set $errorPtr (i32.const 128))
    (global.set $errorLen (i32.const 65))
    (i32.const 1)))
