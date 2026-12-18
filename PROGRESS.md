# Coil on `feature/coil`

`cargo test --locked` exercises the path diamond, patches, crate names and
lock validation. Try `cargo run -- -C examples/diamond why wire`.

Upstream `anthropics/rattle@3237c1496bb7566637d2bacf51c67d8c984d4e56`,
Bazel 9.3.1. In `rattle/tests/outside`, `bazel build --nobuild :program`
passed. A separate hand-written `bazel build //app:demo` passed analysis
then stopped at the missing `build/rattle`. Bazel rejected two owners of
`wire` as expected. The compiler bootstrap is running with `JOBS=3`.

Next, pin Git sources and test updates against moving refs. Build the same
graph through Rattle, then add local registry resolution and workspace programs.
