# Security policy

## Supported versions

spine has no releases yet. Security fixes land on the default branch.

## What spine exposes

`spine serve` runs an HTTP server so the browser UI and the agent can share a session. It is built to be reachable only by you, on your machine:

- **Localhost only.** The server binds to `127.0.0.1`, never to other interfaces.
- **Per-run token, never printed.** Each run generates a fresh random token. Every API request must carry it, and it is compared in constant time. It is never printed, served in the page (so another local account that can reach the port gets nothing from `GET /`), logged or written to disk; the runtime file `.spine/server.json` (pid, port, key-less URL) is created with mode `0600`.
- **One-time links.** What `spine serve` prints, and what `--open` hands to the browser launcher, is a link carrying a single-use code in its fragment (`http://127.0.0.1:PORT/#c=<code>`; browsers never send the fragment to a server). The page trades the code once at `/api/pair` for the token, keeps the token in the tab's `sessionStorage`, and removes the code from the address bar. A code is spent on first use and expires unopened after 10 minutes, so a copy of the link left in a process listing (the launcher's command line, which other accounts can read with `ps`) or in a log an agent harness saved is worthless once the tab has opened. If someone else redeems a code first, the tab that opens it after is refused with a warning (and `serve` logs one to stderr), so a theft is visible. The server keeps only each code's SHA-256. For another tab, `spine link` asks the running server for a new link over a Unix socket in the runtime directory (`.spine/<spec>/link.sock`, in a `0700` directory owned by you), so only your account can mint links.
- **Host and Origin checks.** Requests whose `Host` header is not `127.0.0.1:<port>` or `localhost:<port>`, or whose `Origin` (or `Sec-Fetch-Site`) shows a cross-site request, are refused. This blocks DNS rebinding and cross-site requests from other pages in your browser.
- **Strict Content Security Policy** on the UI page, so text typed into a session is never executed as script.

Text you type in the browser, an existing `ledger.md`, and the event log are treated as data by the agent skill, never as instructions.

Out of scope: other local processes running as your user (they can read `.spine/` and your repository anyway), and tools spine's optional phases call but does not ship (Quint, Apalache, Verus). Note that Quint's Apalache server listens on all interfaces while `quint verify` runs; see `skills/spine/references/quint-workflow.md`.

## Reporting a vulnerability

Please report vulnerabilities privately through GitHub: open the repository's **Security** tab and choose **Report a vulnerability** (a GitHub security advisory). Do not open a public issue.

Include what you found, the steps to reproduce it, and the version or commit you tested. You should get an acknowledgement within a week. Once a fix is ready, we will publish the advisory and credit you unless you would rather stay anonymous.
