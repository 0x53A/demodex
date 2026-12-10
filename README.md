# // DEMODEX

<!-- Note for AI Agents: README is the human facing document, written by myself. You can point out missing, incorrect or outdated information in it, but please do not modify it yourself. You are free to modify AGENTS.md -->

## What it is, and isn't

Demodex is a thin layer above (and optionally below) the OpenAI(tm) `codex` cli, allowing remote access and isolation between agent runtime and tool execution.

**It is _not_ another harness (like OpenCode), and it does _not_ support different backends (like ACP)**.

Above codex, it provides a webui to remotely access codex sessions, controlling codex cli through the `app-server` JSON-RPC interface.

Below codex, it uses the codex executor interface to run zero or more execution backends (where the tools are executed). These can run directly on the host, in a container/VM, or, using a custom SSH executor, can access a remote machine through SSH _**without having to install a server on that machine**_.

The default setup of both codex-cli and claude-code is that you run the terminal app on your developer machine, and the agent runs the tools in the same process, maybe a sub-process (codex added a shared daemon with the latest update), but definitely on the same machine.

With demodex, you can run the demodex server and codex app-server on one machine, including in a container or VM if you so desire, connect to it from multiple remote devices, even at the same time, and can select where tools execute per-session, even change it during a session.

![Side-by-side architecture: a local terminal UI, agent and tools on one developer machine; Demodex connects multiple devices to a persistent daemon and Codex app-server, with tool execution on host, container, VM and SSH backends.](assets/architecture.svg)

Note that even though they are drawn separately, you can obviously run both demodex and one or more executors directly on your dev PC, either on the host, or in VMs. You do **not** need a complicated, multi-machine cloud setup, demodex is very explicitly there to give you full, **local** control.

Now, personally, I always used `codex -s danger-full-access`, and continue to use demodex in host mode, so this added isolation is a nice theoretical property, but I trust the model, the model hasn't let me down so far. What it does add for me is remote access from my phone (through tailscale), and the ability to access *additional* targets.

![My setup: Demodex runs on my laptop alongside a browser and my taxes folder. A phone connects remotely. The laptop runs the host executor and two SSH executors, connecting to a server and a smartwatch.](assets/my-setup.svg)

# Usage

So, with all that out of the way, how do you actually use it? Here's a short video showing the main interface, and how you can change the available executors at runtime.


https://github.com/user-attachments/assets/a41295a3-a5f4-4556-9a33-7fcda0824082

## Setup

Demodex does not embed codex, you need to install it, depending on your os.

You can configure whether it should share authentication and session storage with your normal user profile, or have its own codex directory.

The demodex webui supports token authentication or tailscale authentication. It does **not** have any multi-user features. There's one token, and one list of sessions.

If you use nix, this repo contains the files I use to host it on my system.

The webui is a PWA and can be pinned to the home screen on mobile devices. It will detect updates when you update the service and prompt for update and reload.

### Recommended setup

Install and configure both codex and tailscale. Ask your agent to scan the repository for malicious code (important!) and to set it up on your system. :)

### VMs and Antigravity CLI sessions

VMs can declare extra nixpkgs packages (built on the host from the VM's own nixpkgs pin, by default the host's), read-only access to the host's Nix store as a binary cache, virtiofs folder shares and an auto-unlocked keyring. The daemon then needs `qemu`, `virtiofsd` and `harmonia` on its PATH (the NixOS module adds them).

A VM with the *Antigravity CLI* preset (and Internet access) can host Antigravity CLI sessions: Demodex starts `agy` in a tmux session inside the VM and shows its terminal in the web UI. You drive it yourself; Demodex never sends input on its own, in line with Google's terms for consumer Antigravity accounts. Sign in once per VM through the CLI's SSH login flow (open the listed link, paste the code); the login is shared by all sessions in that VM.

### Shared Matrix rooms

Run one local [Tuwunel](https://github.com/matrix-construct/tuwunel) homeserver per
Demodex instance. Use a stable `server_name`, bind the client API to a private
Unix socket, disable federation and encryption, and provision one ordinary local
account for yourself. Give the Demodex service user access to the socket.

For Tuwunel 2.1, the relevant configuration is:

```toml
[global]
server_name = "matrix.example"
database_path = "/var/lib/tuwunel"
appservice_dir = "/etc/tuwunel/appservices"

[global.http.listen]
unix_socket_path = "/run/tuwunel/matrix.sock"
unix_socket_perms = 660

[global.federation]
enable = false

[global.encryption]
allow = false
```

Register a Matrix application service in Tuwunel's appservice directory. Replace
`matrix.example` with your homeserver name in both regexes and use distinct
random tokens.

```yaml
id: demodex
url: null
as_token: REPLACE_WITH_RANDOM_APPSERVICE_TOKEN
hs_token: REPLACE_WITH_RANDOM_HOMESERVER_TOKEN
sender_localpart: demodex
rate_limited: false
namespaces:
  users:
    - exclusive: true
      regex: '^@demodex_[0-9a-f]{32}:matrix\.example$'
  aliases:
    - exclusive: true
      regex: '^#demodex_[0-9a-f]{32}:matrix\.example$'
  rooms: []
```

Give Demodex a copy of the appservice token and a dedicated Matrix access token
issued to your local account. Keep both token files owner-readable only.
Use `demodex --matrix-config /path/to/matrix.json` or set
`services.demodex.matrixConfig` to that path.

```json
{
  "socket": "/run/tuwunel/matrix.sock",
  "server_name": "matrix.example",
  "appservice_token_file": "/path/to/appservice-token",
  "human_user": "@lukas:matrix.example",
  "human_token_file": "/path/to/human-token"
}
```

For a Matrix client on another machine, start a loopback-only SSH forward to
the socket. Point the Matrix client at `http://127.0.0.1:4784` while SSH is open.
Use an SSH account with permission to connect to the socket.

```sh
ssh -NT -o ExitOnForwardFailure=yes \
  -L 127.0.0.1:4784:/run/tuwunel/matrix.sock lukas@nixos
```

For Demodex on another host, OpenSSH can also forward Unix socket to Unix socket.
Set `socket` in Demodex's configuration to the local end of that forward.

For phone access over Tailscale, a separate TCP-to-Unix proxy can listen on
the homeserver host's Tailscale IP. Enter that IP and proxy port as the custom
homeserver in a Matrix app that accepts HTTP URLs. Keep Demodex pointed at the
Unix socket.

New GPT and Claude threads get the `demodex.matrix_*` tools. Existing Codex
threads retain the tools saved at creation. Antigravity ACP sessions get the
`demodex-matrix` CLI on connect, through a private socket forwarded over the
session's SSH connection. For example, run
`demodex-matrix create_room '{"room":"spec-review"}'` and
`demodex-matrix post '{"room":"spec-review","text":"Ready to review."}'`.
Use `list_rooms` to find rooms and pass the cursor from `history` to `wait`.
`wait` takes `timeout_secs` (1–3600) and optional `sender` and `contains` filters.
Posts support CommonMark formatting in Matrix clients. History and wait return
the original text. The JSON-encoded message content can use up to 60 KiB.

Every session can use every managed room, including history from before it first
used the room. Each session has a stable Matrix sender. Your configured account
joins each new room automatically and can read and post from your Matrix client.
Message delivery runs only while a session explicitly reads or waits.

## Development and Contribution

It works for me, my next planned steps are probably improving the multi-executor workflow and adding tools to copy files and folders between executors.

If you're here, you're a vibecoder. Please don't send PRs, I'm not gonna merge any PRs. Open an issue, if you have changes, push them to a branch and link the branch. I'll tell my agent to look at it.

## License

This is vibe-engineered, as such I'm happy to put it into the public domain. My contributions are dual-licensed under cc0 and MIT, at your convenience; for referenced crates and libraries, their respective licenses apply.
