# host-guard

Keeps a remote Linux host reachable over SSH while heavy work runs in Zellij, and shows its
health and limits in a tab. It works with an unmodified Zellij.

Pane shells run together in one capped systemd user slice, `zellij-work.slice`. sshd, the Zellij
server and the dashboard stay outside of it, so they keep the RAM, CPU and disk the slice may not
take. When guarded work reaches the RAM max, the kernel kills its biggest process, not your session.

Needs cgroup v2, systemd and bash 5 (Ubuntu 22.04+, Debian 12+, Fedora, Arch).

## Install, on the remote host

```sh
scp -r contrib/host-guard myhost:          # from your machine
ssh myhost
./host-guard/zellij-guard install
sudo ~/.local/bin/zellij-guard root-setup $USER    # then reboot
```

`root-setup` lets your user limit CPU and disk IO, and turns on lingering, which keeps panes alive
after logout. Without root you still get the RAM and task limits on most distributions; the
dashboard shows which limits the kernel really enforces.

Add the line that `install` prints to `~/.config/zellij/config.kdl`, with the full path:

```kdl
default_shell "/home/me/.local/bin/zellij-guard-shell"
```

Sessions that are already running stay unguarded: start a new one. Then open the tab:

```sh
zellij action new-tab --layout host-guard --name guard
```

## The tab

Select a limit with up/down and change it with left/right. Changes apply at once to running panes
and survive a reboot. `0` removes a limit, `d` restores the defaults.

| Limit | Default |
| --- | --- |
| RAM max | all but 20% of RAM (768 MiB to 4 GiB kept free) |
| Swap max | a quarter of the swap |
| CPU max | 75% of the host on 2 cores, up to 90% on larger ones |
| IO weight | 20 (only works with the bfq scheduler or io.cost) |
| Disk read/write max | none: set it when "io" time lost is high. Covers the disk holding `$HOME` |
| Tasks max | 4096 |

`EVENTS` records OOM kills and host stalls while the tab is open, in
`~/.local/state/zellij-guard/events.log`. Compare their times with your disconnections.

## What is not covered

- Panes started with a command (`zellij run`, `command=` in layouts, resurrected commands) do not
  use `default_shell`. The dashboard counts them as NOT guarded. Use
  `zellij run -- ~/.local/bin/zellij-guard run make -j8`.
- Docker containers and system services run outside of your user's slice. Limit them separately
  (`docker run --memory --cpus`).
- Connections dropped by the network. If there are drops but no stall or pressure, set this in
  `~/.ssh/config` on your own machine:

  ```
  Host myhost
      ServerAliveInterval 15
      ServerAliveCountMax 8
  ```

Remove with `zellij-guard uninstall`, and delete the `default_shell` line from your config.
