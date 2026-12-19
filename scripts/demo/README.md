# Demo recorder

`record.mjs` plays the worked example in [`session.mjs`](session.mjs) against a real
`spine serve`, sending the agent's steps through the `spine` CLI and clicking the user's rulings in
headless Chromium. It writes:

- `examples/notes-sync/docs/spec/` (the event log and the rendered ledger), and
- `docs/demo.gif`, the README's demo, assembled from screenshots of the UI.

It needs no display. From the repository root:

```sh
cargo build --release
npm ci --prefix scripts/demo
npx --prefix scripts/demo playwright-core install chromium   # once
node scripts/demo/record.mjs
```

On Linux, Chromium needs some system libraries; `npx playwright install-deps chromium` lists and
installs them. Options: `--spine <path>` (default `target/release/spine`), `--no-gif` (only the
example), `--frames <dir>` (also save each frame as a PNG, for review).

Timestamps in the log are the recording's, so every run changes the log; the rendered ledger
changes only if the session or the renderer did. Commit the example and the GIF together.
