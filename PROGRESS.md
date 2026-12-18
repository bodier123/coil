# Coil on `feature/coil`

`cargo test --locked` covers the local and Git diamonds, moved tags,
concurrent updates, corrupt locks, failed plans and Bazel input staging.
A SIGKILL injected at lock replacement also preserved the old lock.

With `COIL_RATTLE` pointing to `anthropics/rattle` at
`3237c1496bb7566637d2bacf51c67d8c984d4e56` and Bazel 9.3.1 prepared,
`cargo test --test rattle analyze_git_program_offline -- --ignored`
passed with sockets blocked externally. The generated graph and a hand-written
one both analyzed 8,305 targets. No executable yet. The latest
`coil -C examples/diamond build --locked --offline` stopped at missing
`rattle/build/rattle`. AnTT built and bootstrap stage 1 is running.

Next, finish the executable and failure checks with
`cargo test --test rattle -- --ignored --test-threads=1`.
In parallel, check local registry resolution against an exhaustive oracle.
