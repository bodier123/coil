# Coil on `feature/coil`

`cargo test --locked` passes on Rust 1.89 and stable (65 fast tests). The
1.89 run and both Rattle analysis tests passed with sockets blocked. An
HTTPS fetch pinned the diamond subdirectories at `be73314`. After the
branch advanced, `fetch --locked` recovered that commit into an empty
cache and `update wire --dry-run` showed all three packages moving together.

| Coverage | Where to run it |
| --- | --- |
| Shared dependencies, ordering, overrides and lock replacement (R1, R5–6, L1, L3–4) | `tests/local.rs` |
| Conflicts, moving refs and competing updates (R2, L1–2, L5) | `tests/git.rs` |
| Backtracking, separate binaries, archives and registries (R2–5, F1–3, C3) | `tests/registry.rs` and `src/resolve/oracle.rs` |
| Build identity, snapshots, missing outputs, concurrent runs and explanations (B1–4, D1) | `src/build` and `tests/rattle.rs` |
| Cleanup boundaries (C1–2) | `tests/clean.rs` |

The solver checks cycles during selection. PubGrub 0.4 accepted a cyclic
solution with an acyclic release available. The differential test enumerates
release subsets for 4,000 small graphs, including changes to crate names.
An extended run passed 200,000 cases. Backtracking directly to the parents
for disjoint ranges cut a 500-by-500 release fixture from 3.46 s to 24 ms.

The direct driver targets `anthropics/rattle` revision
`3237c1496bb7566637d2bacf51c67d8c984d4e56`.
Compared with the upstream rules, Coil retains proof input tracking and checks
the full Linux logic once. The diamond's 65 build and 72 test steps agree on
the ordered dependencies, logic libraries and proof files.

`coil -C examples/diamond build --locked --offline -j2` stopped at missing
`rattle/build/rattle`. Bootstrap paused after stage 1. Its skipped and
uncompiled lists match upstream. With sockets blocked, `build/stage1/bootstrap`
produced both interfaces for `examples/diamond/wire/src/lib.rt`.

Resume the existing checkout at stage 2. Starting `bootstrap.sh` from the
top deletes the completed stage. After stages 4 and 5 match, retry the
build and run `cargo test --locked -- --ignored --test-threads=1 --nocapture`
with sockets blocked. The executable parts of R4 and B1–4, test harness,
comparison with the hand-written target and fresh project still need the
final compiler.
