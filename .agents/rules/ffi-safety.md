---
trigger: glob
globs:
  - "crates/hlx-ffi/**"
  - "examples/c_embed/**"
description: C ABI memory safety, panic boundary, ownership, and cbindgen synchronization rules for hlx-ffi.
---
# C ABI Safety Rules (`hlx-ffi`)

1. **Zero Unwind Across FFI:** Wrap **every** `extern "C"` function body in `std::panic::catch_unwind`. On panic, store a diagnostic string in thread-local storage and return `HLX_ERR_INTERNAL_PANIC`.
2. **Null Pointer Hygiene:** Validate all pointer parameters before dereferencing; return `HLX_ERR_NULL_PTR` on unexpected nulls. Every `hlx_*_free(ptr)` function MUST accept `NULL` as a safe no-op.
3. **Explicit `unsafe` Discipline:** Enable `#![deny(unsafe_op_in_unsafe_fn)]` and document every `unsafe` block with a `// SAFETY:` comment explaining pointer validity, alignment, and lifetime.
4. **ABI Stability:** All exported structs MUST be `#[repr(C)]` and use fixed-width integer types (`uint32_t`, `uint64_t`, `size_t`, `double`, `float`, `bool`). Never expose Rust `String`, `Vec`, or slices directly.
5. **Header Synchronization:** Regenerate and verify `include/hotlatex.h` via `cbindgen`. Compile `examples/c_embed/main.c` with `-std=c11 -Wall -Wextra -Werror` and verify zero leaks/crashes.
