---
trigger: glob
globs:
  - "crates/hlx-backend-tex/**"
description: Unix process checkpointing, zombie-process prevention, and cross-platform gating rules for hlx-backend-tex.
---
# Checkpointed TeX Bridge Rules (`hlx-backend-tex`)

1. **Cross-Platform Gating:** Gate all POSIX `fork()`, `SCM_RIGHTS`, `SIGTERM`, and `waitpid` code strictly under `#[cfg(unix)]`. Non-Unix targets must compile cleanly and return `BackendError::UnsupportedPlatform`.
2. **Zero Orphan / Zombie Processes:** Every terminated child snapshot MUST be reaped with `waitpid` and cleaned up deterministically in `Drop`. Set `PR_SET_PDEATHSIG(SIGTERM)` on Linux children so no worker outlives the host process.
3. **Sound Rollback Invariant:** A snapshot may be resumed for an edit at `(file_id, edit_offset)` **only if** every file previously read by that snapshot has `seen_pos <= edit_offset` and unchanged `ContentHash` for all other read files. When in doubt, invalidate and fall back to an earlier snapshot or fresh root worker.
4. **Streaming Tolerance:** XDV page translation (`BOP`..`EOP`) and SyncTeX sheet ingestion (`{page`..`}`) MUST emit per-page results immediately without requiring a complete document or `<Postamble>`.
5. **`unsafe` Discipline:** Keep `unsafe` confined to minimal syscall wrappers with `#![deny(unsafe_op_in_unsafe_fn)]` and `// SAFETY:` comments.
