---
name: hlx-execute-task
description: Standard step-by-step runbook for implementing a sequential hotlatex (hlx) task (T01-T12) from docs/tasks/, verifying all acceptance criteria, and opening a review-ready Pull Request.
---
# Execute a `hotlatex` (`hlx`) Task

Follow these steps strictly in order:

## 1. Pre-Flight Check
1. Read `AGENTS.md`, `ARCHITECTURE.md`, and the target task spec `docs/tasks/TXX-*.md`.
2. Verify every task listed in `Depends On` is already merged on `main` (`git log -n 10 --oneline`). If a dependency is missing, stop and report it.
3. Create a clean branch from `main`:
   ```bash
   git checkout main && git pull --ff-only
   git checkout -b feat/tXX-<short-slug>
   ```

## 2. Plan & Implement
1. Break the task's **Section 2 (Detailed Functional Specification)** and **Section 3 (Edge Cases & Constraints)** into a checklist before editing code.
2. Check **Section 4 (Non-Goals / Out of Scope)** and avoid adding out-of-scope features.
3. Keep public APIs clean, documented with rustdoc comments, and backed by strongly-typed `thiserror` error enums.
4. Write unit and integration tests covering **every** item in **Section 5 (Acceptance Criteria & Verification)**—never stub or weaken assertions.

## 3. Mechanical Verification Gate
Run every check and fix all issues before committing:
```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo check -p hlx-vfs -p hlx-span -p hlx-scene -p hlx-spatial -p hlx-pdf-inc --target wasm32-unknown-unknown
```
If the task emits or modifies PDFs (`T06`, `T07`, `T10`, `T12`), also run the `hlx-pdf-verify` skill.

## 4. Commit & Open Pull Request
1. Commit with a concise conventional commit message (e.g., `feat(hlx-spatial): implement per-page R*-tree spatial index and dirty rects`).
2. Push the branch: `git push -u origin feat/tXX-<short-slug>`.
3. Open a PR targeting `main` with `Closes #<issue_number>` in the body and a checklist summarizing how each acceptance criterion in Section 5 was verified.
4. **Do NOT merge the PR**—leave it open for orchestrator review.
