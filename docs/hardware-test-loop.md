# Change → build → deploy → verify on hardware

The maintainer's loop for testing a change on a real RK3588 device. Release packages are **not** built in the cloud; only the WSL2 host below produces them. Buildroot/image changes land as code plus build and verify steps, not as prebuilt images.

## Topology

```
Mac (Claude Code Remote Control, ~/Downloads/RustLang/rustkvm)
  └─ ssh foxx@192.168.1.173         Windows jump host (OpenSSH for Windows, default shell cmd.exe)
       └─ wsl.exe → WSL2            repo: /home/foxx/obj/RK3588/jetkvm/rustkvm  (only place packages are built)
Device: ssh root@192.168.1.6        RK3588, dropbear
```

- IPs are LAN addresses: eth1 `192.168.1.6` is stable, eth0 gets `192.168.1.2` by DHCP. `192.168.1.221` is no longer the device.
- Mac: key `~/.ssh/id_ed25519`, loaded into the keychain / ssh-agent.
- Windows: `foxx` is an administrator, so authorized keys live in `C:\ProgramData\ssh\administrators_authorized_keys`, not `~/.ssh`. `ssh-copy-id` does not work there; append the public key to that file by hand.
- Device: keys live in `/userdata/dropbear/.ssh/authorized_keys`.
- Never commit passwords or private keys.

## Steps

1. **Build** (in WSL, on the branch under test) with the devkit container, which builds the frontend and the device binary together:
   ```bash
   scripts/devkit.sh run scripts/build-app.sh
   ```
   Output: `out/app/rustkvm_app-aarch64-unknown-linux-gnu`. In a git worktree run `scripts/devkit.sh run env GIT_REVISION=<sha> GIT_BRANCH=<name> scripts/build-app.sh`, otherwise the app reports revision `unknown`. A cold build takes several minutes; run it inside tmux.
2. **Stop the app** through the init script, which stops the supervisor, sends SIGTERM and waits for the clean exit (never `-9`, see below; the device's busybox has no `pkill`):
   ```bash
   ssh root@192.168.1.6 '/etc/init.d/S99rustkvm stop'
   ```
3. **Copy** the binary to the device: write `/userdata/rustkvm/bin/rustkvm_app.new` (e.g. `ssh root@192.168.1.6 'cat > /userdata/rustkvm/bin/rustkvm_app.new' < file`), then `mv` it over `rustkvm_app`.
4. **Start**: `ssh root@192.168.1.6 '/etc/init.d/S99rustkvm start'`
5. **Verify**: tail `/userdata/rustkvm/log/rustkvm_app.log`, and load the web UI at https://192.168.1.6/ (http also serves).

`dev_deploy.sh` does steps 1 to 4 from a host that can build and reach the device directly; this loop spells them out because the build host sits behind the jump host.

## Caveats

- **Watchdog**: `killall -9` / `fuser -k` on a running `rustkvm_app` reboots the device. Always stop it with `S99rustkvm stop`; a bare kill also makes the supervisor treat the exit as a crash and restart it.
- **Strict config**: `/userdata/rustkvm/config.toml` is parsed with `deny_unknown_fields`. With an unknown key the file is rejected as a whole: the app logs an error and runs on `config.toml.bak`, the last good copy, or does not start if there is none (deprecated `ai_*` keys are ignored with a warning; others are not). Back the file up (`cp config.toml config.toml.bak.<tag>`) before editing, and remove only the offending key.
- **Claude Code auto mode on the Mac**: plain `ssh foxx@192.168.1.173 '...'` and `ssh root@192.168.1.6 '...'` are allowed by rules in `~/.claude/settings.json` (rules load only in a new session; do not put options like `-o` before the host, it breaks the prefix match). These get blocked: piping a script into `wsl.exe`, chaining a local command after an ssh command, and running curl from the Mac against the device (curl from the device itself works). cmd.exe quoting is fragile, so a committed deploy script run through one of the allowed prefixes is the preferred next step.

For multi-hour stability and leak runs on top of this loop, see [soak-testing.md](soak-testing.md).
