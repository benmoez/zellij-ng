# docker-tab

A Docker tab for Zellij, in the spirit of Docker Desktop: containers, images and volumes, with
live status, CPU and memory. It uses the `docker` command of the host Zellij runs on, and works
with an unmodified Zellij (tested with 0.46.2).

## Install

Build it with the toolchain of this repository:

```sh
cd contrib/docker-tab
cargo build --release --target wasm32-wasip1
```

Copy the plugin and its layout to the host that runs Zellij, here `myhost`:

```sh
ssh myhost mkdir -p .config/zellij/plugins .config/zellij/layouts
scp target/wasm32-wasip1/release/docker-tab.wasm myhost:.config/zellij/plugins/
scp docker.kdl myhost:.config/zellij/layouts/
```

Then, inside a Zellij session on that host:

```sh
zellij action new-tab --layout docker --name Docker
```

The first time, press `y` to let it run commands. Your user must be able to run `docker ps`
without sudo. After an update of the plugin, start a new session: a running one keeps the old version.

## Use

Click, or use the keys. The buttons at the bottom show what the selected row allows.

| Key | |
| --- | --- |
| `↑` `↓`, `Tab`, `1` `2` `3` | select a row, change view |
| `/` | filter |
| `s` `x` `r` `p` | start, stop, restart, pause or resume |
| `l` or `Enter` | follow the logs |
| `e` | shell in the container |
| `i` | inspect |
| `n` | run a new container from the selected image |
| `a` | pull an image |
| `d` | delete, after a confirmation |

- Containers of a Compose project are grouped. On the project's row, actions apply to all of its
  containers that are shown, so a filter narrows them.
- Logs, shells and pulls open in a floating pane. `Ctrl+c` stops one, and closes it once stopped.
- Deleting a running container kills it. Volumes are kept. Images and volumes in use are refused
  by Docker, and are never forced.
- Nothing runs while the tab is hidden.

## Develop

`cargo test --target <your host target>`, for example `x86_64-unknown-linux-gnu`. Plain
`cargo test` works too, as this folder has no default target.
