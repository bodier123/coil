# Coil on `feature/coil`

`cargo test --locked` covers path and disposable Git diamonds, stale and
corrupt locks, moved tags, competing updates and failed plans. Try
`cargo run -- -C examples/diamond why wire`. A local SIGKILL at the lock
rename left the old bytes intact.

Upstream `anthropics/rattle@3237c1496bb7566637d2bacf51c67d8c984d4e56`,
Bazel 9.3.1. Upstream and hand-written targets passed analysis, including
the test harness with sockets blocked and network profiling disabled.
`bazel build //app:demo` stopped at missing `build/rattle`. The compiler
bootstrap is running with `JOBS=3`.

Next, generate and run those targets from the locked graph. Then add
local registry resolution and separate workspace programs.
