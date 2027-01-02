# DMXP-WebUI

Shows in the browser what goes on in a [DMXP](https://github.com/neerajvipparla/DMXP-MPMC) region:
channels, how full they are, their rates, and the programs that have the region open.

It is a program of its own, not part of DMXP. It reads the region once every 15 seconds, however many
browsers are watching, so watching costs DMXP next to nothing.

## Build and run

Linux and macOS, Rust 1.83 or later.

```sh
git clone --recurse-submodules https://github.com/neerajvipparla/DMXP-WebUI
cd DMXP-WebUI
cargo build --release
./target/release/dmxp-webui --region my-region
```

Then open <http://127.0.0.1:7780>. In a clone made without `--recurse-submodules`, run
`git submodule update --init` first.

## Options

| Option | Meaning |
|---|---|
| `--region NAME` | the region to show; default: `DMXP_REGION`, or DMXP's default |
| `--listen ADDRESS` | `127.0.0.1` or `[::1]` with a port; default `127.0.0.1:7780` |
| `--every SECONDS` | how often to read, 1 to 3600; default 15 |
| `--names FILE` | labels for channels that have only a number |
| `--allow-changes` | let the page grow channels |
| `--allow-contents` | let the page show message contents |
| `--help`, `--version` | |

`--option value` and `--option=value` both work.

A channel that programs open by name, like `Producer::open("jobs")`, shows that name. One that they
open by number has no name in DMXP. A names file gives such channels labels, which only this page
knows, one per line: the number (0 to 255), a space, then the label (at most 80 characters). Blank
lines and lines that start with `#` are ignored. If the channel has a name of its own, that one is
shown instead. The file is read once, at the start.

```
# queues of the shop
1 jobs
2 dead letters
```

## What it can and can't do

- It is a beta.
- It shows channels, programs, the store for large messages and recent events. With the options above
  it can also grow a channel and show the next message without taking it.
- Opening a channel creates it, so a program with a typo in the name doesn't fail. The page points out
  channels where messages wait and nobody receives, and channels where somebody receives but nobody
  has ever sent.
- It only opens the region, and never creates a channel.
- To DMXP it is one more process that has the region open. Like every such process, it helps to clean
  up after programs that crashed.
- History is kept in memory only. It starts when the WebUI starts and is gone when it stops.
- A region that doesn't exist yet is waited for.

## Security

There is no login, and the program only listens on this machine. A DMXP region is only readable by its
own user, but **every local user of the machine who can reach the port can see the page**. With
`--allow-contents` they can all read messages, and with `--allow-changes` they can all grow channels.

To use it from another machine, forward the port over SSH and open the same address there:

```sh
ssh -L 7780:localhost:7780 host
```

Websites that are open in your browser can send requests to your own machine. They are turned away:
every request has to name this machine in `Host`, a change also needs a header that another site can't
send and, if there is an `Origin`, the page's own, and there are no CORS headers.

A program on this machine that opens very many connections can stop the WebUI from answering until
it closes them.

## Licence

MIT or Apache-2.0, at your choice: see `LICENSE-MIT` and `LICENSE-APACHE`.
