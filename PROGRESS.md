# Coil on `feature/coil`

`cargo test --locked` covers path, Git and registry graphs, corrupt pins,
concurrent writers, interrupted extraction, and 4,000 small graphs checked
against exhaustive assignments. Workspace binaries can select different
majors of one crate and fetch their own closure with `fetch --locked -p`.
A SIGKILL before lock replacement left the original lock usable.
Cleaning the analyzed workspace preserved its lock and archive digests.
`--json` covers queries, resolution and cleanup. An update explains which
requirement forced each change and reports the first rejected alternative.

PubGrub 0.4 solved the wire diamond but accepted a cycle even with an
acyclic release available. Coil checks cycles and emitted crate names
while selecting versions, before fetching archives.

With `COIL_RATTLE` pointing to `anthropics/rattle` at
`3237c1496bb7566637d2bacf51c67d8c984d4e56` and Bazel 9.3.1 prepared,
`cargo test --test rattle -- --ignored analyze_git_program_offline explains_analysis_changes_and_rejects_a_cold_cache`
passed with sockets blocked externally. Generated and hand-written graphs
both analyzed 8,305 targets. `--explain` identified source, profile and
verification changes. A cold offline cache failed with Bazel status 32.
The last
`coil -C examples/diamond build --locked --offline` stopped at missing
`rattle/build/rattle`. AnTT built and bootstrap stage 1 is running.

Two independent targets named `demo` also analyzed offline with different
`wire` majors. Next, check Rust 1.89 and fast CI. Once the compiler is ready,
run `cargo test --locked -- --ignored --test-threads=1` and
compare the executables with the hand-written targets.
