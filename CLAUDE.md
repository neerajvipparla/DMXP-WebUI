# CLAUDE.md

DMXP-WebUI is a separate program that shows a DMXP region in the browser. Rust, one binary, no build
step for the page. It must not slow DMXP down: it reads once per interval (15 s), whoever is watching.

```sh
git submodule update --init          # DMXP and its store, pinned, in deps/
cargo build && cargo test
cargo clippy --all-targets -- -D warnings
node dev/check.mjs                    # the page in headless Chrome, against dev/mock.mjs; about 75 s
```

| Path | Contents |
|---|---|
| `src/api.rs`, `docs/API.md` | what the parts agree on; change both together |
| `src/reader.rs` | the only code that touches DMXP |
| `src/http.rs`, `src/main.rs` | web server, command line |
| `web/` | the page: plain HTML, CSS and JavaScript, no libraries, built into the binary |
| `docs/design/` | `direction.md` has the design rules, `mockup.html` is the accepted design |

- Never edit `deps/`. Never delete lock files or shared memory while a program uses the region.
  Tests use a region name of their own and remove only that region, with `Region::reset`.
- Everything read from shared memory is untrusted: no panics, no unbounded work. The page escapes it.
- Growing a channel and showing contents stay off unless the operator allows them on the command line.
- No logo.
