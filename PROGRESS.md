# Coil on `feature/coil`

Path, Git and local registry sources resolve per program. `cargo test --locked`
covers shared and conflicting dependencies, cycles, conservative updates, lock
validation, cache corruption and cleanup. The solver also agrees with exhaustive
search on 4,000 small graphs. PubGrub 0.4 accepted a cyclic solution when an
acyclic release was available. A separate SIGKILL before lock replacement left
the old file intact.

Coil now calls Rattle directly. The previous generated project needed 8,305
configured targets just to analyze the diamond. The native plan has 65 steps,
including the standard library and proof checks. It reads Rattle's own test
sources and runner, and keeps checked logic in a private per-user cache.
`--unproved` is explicit and uses a separate executable path.

With `COIL_RATTLE` at `anthropics/rattle` revision
`3237c1496bb7566637d2bacf51c67d8c984d4e56`, both offline analysis tests passed
with sockets blocked externally. All 42 logic libraries matched an independent
digest. Rust 1.89 and stable passed the fast suite.

`coil -C examples/diamond build --locked --offline -j2` stopped at the missing
`rattle/build/rattle`. Bootstrap is in stage 1. Next, run
`cargo test --locked -- --ignored --test-threads=1 --nocapture` with sockets
blocked, compare against the hand-written target and exercise a fresh project.
