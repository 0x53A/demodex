//! Declarative VM additions: package profiles from a per-VM nixpkgs pin, the
//! host store as a read-only binary cache, virtiofs shares and a keyring.
//!
//! Packages are evaluated and built on the host, then realised in the guest
//! from the forwarded cache (or imported over SSH when the cache is disabled),
//! so isolated VMs never need Internet access or local builds.
use anyhow::{Context, Result, bail, ensure};
use demodex_protocol::{EnvironmentConfig, FolderShare, NixpkgsPin};
use std::path::{Component, Path, PathBuf};
use tokio::process::{Child, Command};

/// Guest profile that holds the packages selected for the VM.
pub(crate) const PROFILE: &str = "/nix/var/nix/profiles/demodex";
/// Address QEMU forwards to the host cache, reachable with isolated networking.
pub(crate) const CACHE_URL: &str = "http://10.0.2.100";

const MAX_PACKAGES: usize = 100;
const MAX_SHARES: usize = 16;
const RESERVED_GUEST: [&str; 9] = ["/nix", "/etc", "/proc", "/sys", "/dev", "/run", "/boot", "/bin", "/usr"];

pub(crate) fn valid_attribute(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 200
        && name.split('.').all(|segment| {
            !segment.is_empty()
                && !segment.starts_with('-')
                && segment.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | '\''))
        })
}

/// Normalize and validate a configuration. Share host paths are canonicalized;
/// they must be existing directories that are neither `/`, the daemon user's
/// home or one of its ancestors, nor inside/around the daemon state directory.
pub(crate) fn validate(config: &EnvironmentConfig, home: &Path, state: &Path) -> Result<EnvironmentConfig> {
    let mut packages = Vec::new();
    for name in &config.packages {
        let name = name.trim();
        ensure!(valid_attribute(name), "invalid nixpkgs attribute name: {name:?}");
        if !packages.iter().any(|existing| existing == name) {
            packages.push(name.to_string());
        }
    }
    ensure!(packages.len() <= MAX_PACKAGES, "at most {MAX_PACKAGES} packages are supported");
    let nixpkgs = config.nixpkgs.trim().to_string();
    ensure!(
        nixpkgs.len() <= 500 && !nixpkgs.starts_with('-') && !nixpkgs.chars().any(|c| c.is_whitespace() || c.is_control()),
        "invalid nixpkgs flake reference"
    );
    ensure!(config.shares.len() <= MAX_SHARES, "at most {MAX_SHARES} folder shares are supported");
    let home = home.canonicalize().unwrap_or_else(|_| home.to_path_buf());
    let state = state.canonicalize().unwrap_or_else(|_| state.to_path_buf());
    let mut shares: Vec<FolderShare> = Vec::new();
    for share in &config.shares {
        let host = Path::new(share.host.trim());
        ensure!(host.is_absolute(), "share host path must be absolute: {}", share.host);
        reject_share_symlinks(host)?;
        let host = host.canonicalize().with_context(|| format!("share host path does not exist: {}", share.host))?;
        ensure!(host.is_dir(), "share host path is not a directory: {}", host.display());
        ensure!(!home.starts_with(&host), "refusing to share {}: it contains the home directory", host.display());
        ensure!(
            !host.starts_with(&state) && !state.starts_with(&host),
            "refusing to share {}: it overlaps the Demodex state directory",
            host.display()
        );
        let guest = normalize_guest(share.guest.trim())?;
        ensure!(
            !shares.iter().any(|existing| existing.guest == guest),
            "duplicate guest mount point: {guest}"
        );
        shares.push(FolderShare { host: host.to_string_lossy().into_owned(), guest, writable: share.writable });
    }
    Ok(EnvironmentConfig {
        packages,
        allow_unfree: config.allow_unfree,
        nixpkgs,
        host_cache: config.host_cache,
        keyring: config.keyring,
        shares,
    })
}

pub(crate) fn reject_share_symlinks(path: &Path) -> Result<()> {
    let mut prefix = PathBuf::new();
    for component in path.components() {
        prefix.push(component);
        let metadata = prefix.symlink_metadata()
            .with_context(|| format!("inspect share path {}", prefix.display()))?;
        ensure!(!metadata.is_symlink(), "share path contains a symlink: {}", prefix.display());
    }
    Ok(())
}

fn normalize_guest(path: &str) -> Result<String> {
    let path = Path::new(path);
    ensure!(path.is_absolute(), "share guest path must be absolute");
    let mut normal = PathBuf::from("/");
    for component in path.components() {
        match component {
            Component::RootDir => {}
            Component::Normal(part) => normal.push(part),
            _ => bail!("share guest path must not contain '.' or '..'"),
        }
    }
    let text = normal.to_str().context("share guest path must be UTF-8")?.to_string();
    ensure!(text != "/", "share guest path must not be /");
    ensure!(!text.contains('\n') && !text.contains('\0'), "invalid share guest path");
    ensure!(
        !RESERVED_GUEST.iter().any(|reserved| normal.starts_with(reserved)),
        "share guest path {text} is reserved by the guest system"
    );
    ensure!(text != "/home" && text != "/home/worker", "share guest path must be below /home/worker, not the home itself");
    Ok(text)
}

/// Whether this configuration installs a guest package profile.
pub(crate) fn wants_packages(config: &EnvironmentConfig) -> bool {
    !config.packages.is_empty() || config.keyring
}

/// Resolve and fetch the nixpkgs source on the host. The empty reference uses
/// the host's `nixpkgs` registry entry, which follows the host system pin.
pub(crate) async fn resolve_pin(reference: &str) -> Result<NixpkgsPin> {
    let reference = if reference.is_empty() { "nixpkgs" } else { reference };
    let output = Command::new("nix")
        .args(["flake", "metadata", "--json", "--no-write-lock-file", "--"])
        .arg(reference)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .context("run nix flake metadata")?;
    ensure!(
        output.status.success(),
        "could not resolve nixpkgs {reference}: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    let metadata: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    let text = |value: &serde_json::Value| value.as_str().map(str::to_string);
    let path = text(&metadata["path"]).context("nix flake metadata reported no store path")?;
    ensure!(path.starts_with("/nix/store/"), "nixpkgs source is not in the Nix store");
    Ok(NixpkgsPin {
        reference: reference.into(),
        url: text(&metadata["url"]).or_else(|| text(&metadata["lockedUrl"])).unwrap_or_default(),
        nar_hash: text(&metadata["locked"]["narHash"]).unwrap_or_default(),
        path,
    })
}

const PACKAGES_EXPRESSION: &str = r#"{ source, attrs, unfree }:
let
  pkgs = import (builtins.storePath source) { system = "x86_64-linux"; config.allowUnfree = unfree == "1"; };
  get = name: pkgs.lib.getAttrFromPath (pkgs.lib.splitString "." name) pkgs;
in pkgs.buildEnv {
  name = "demodex-vm-packages";
  paths = map get (builtins.fromJSON attrs);
  ignoreCollisions = true;
}"#;

/// Build the package profile on the host. `link` becomes its GC root and the
/// pin's source tree is rooted next to it.
pub(crate) async fn build_packages(config: &EnvironmentConfig, pin: &NixpkgsPin, link: &Path) -> Result<PathBuf> {
    let mut attrs = config.packages.clone();
    if config.keyring && !attrs.iter().any(|a| a == "gnome-keyring") {
        attrs.push("gnome-keyring".into());
    }
    let source_root = link.with_file_name("nixpkgs-source");
    run_nix(Command::new("nix-store").args(["--realise", &pin.path, "--add-root"]).arg(&source_root))
        .await
        .context("root the VM nixpkgs source")?;
    let output = run_nix(
        Command::new("nix")
            .args(["build", "--impure", "--print-out-paths", "--out-link"])
            .arg(link)
            .args(["--expr", PACKAGES_EXPRESSION, "--argstr", "source", &pin.path, "--argstr", "attrs"])
            .arg(serde_json::to_string(&attrs)?)
            .args(["--argstr", "unfree", if config.allow_unfree { "1" } else { "0" }]),
    )
    .await
    .context("build VM packages on the host")?;
    let path = output.lines().last().context("nix build reported no output path")?.trim();
    ensure!(path.starts_with("/nix/store/"), "unexpected package profile path {path}");
    Ok(PathBuf::from(path))
}

async fn run_nix(command: &mut Command) -> Result<String> {
    let output = command.stdin(std::process::Stdio::null()).kill_on_drop(true).output().await?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if let Some(line) = stderr.lines().find(|line| line.contains("has an unfree license")) {
            bail!("{}; enable unfree packages for this VM to install it", line.trim().trim_end_matches(','));
        }
        // Nix errors can be long; keep the end, which carries the cause.
        let tail: Vec<_> = stderr.lines().rev().take(12).collect::<Vec<_>>().into_iter().rev().collect();
        bail!("{}", tail.join("\n"));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// One harmonia instance per daemon serves the host store over a private socket.
pub(crate) struct HostCache {
    child: Child,
    pub socket: PathBuf,
    pub public_key: String,
}

impl HostCache {
    pub(crate) async fn start(root: &Path) -> Result<Self> {
        use std::os::unix::fs::PermissionsExt;
        let directory = root.join("host-cache");
        std::fs::create_dir_all(&directory)?;
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))?;
        let secret = directory.join("signing.secret");
        let public = directory.join("signing.public");
        if !secret.exists() {
            let host = std::fs::read_to_string("/etc/hostname").unwrap_or_default();
            let name = format!("demodex-{}-1", host.trim().chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect::<String>());
            let key = run_nix(Command::new("nix").args(["key", "generate-secret", "--key-name", &name])).await?;
            let staging = directory.join("signing.secret.new");
            std::fs::write(&staging, key.trim())?;
            std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o600))?;
            std::fs::rename(&staging, &secret)?;
            let _ = std::fs::remove_file(&public);
        }
        if !public.exists() {
            let output = Command::new("nix")
                .args(["key", "convert-secret-to-public"])
                .stdin(std::fs::File::open(&secret)?)
                .output()
                .await?;
            ensure!(output.status.success(), "could not derive the cache public key");
            std::fs::write(&public, String::from_utf8_lossy(&output.stdout).trim())?;
        }
        let public_key = std::fs::read_to_string(&public)?.trim().to_string();
        let socket = directory.join("harmonia.sock");
        let _ = std::fs::remove_file(&socket);
        let config = directory.join("harmonia.toml");
        // Relative bind (harmonia runs in this directory): absolute socket paths
        // can exceed the Unix socket limit under long data directories.
        std::fs::write(
            &config,
            format!(
                "bind = {}\nworkers = 4\npriority = 30\nsign_key_paths = [{}]\n",
                toml_string("unix:harmonia.sock"),
                toml_string(&secret.to_string_lossy())
            ),
        )?;
        let log = std::fs::File::create(directory.join("harmonia.log"))?;
        let mut child = Command::new(crate::orchestrator::find_binary("harmonia-cache")?)
            .current_dir(&directory)
            .env("CONFIG_FILE", &config)
            .env("RUST_LOG", "warn")
            .stdin(std::process::Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .kill_on_drop(true)
            .spawn()
            .context("launch harmonia-cache (required for the VM host cache)")?;
        for _ in 0..100 {
            if socket.exists() {
                return Ok(Self { child, socket, public_key });
            }
            if let Some(status) = child.try_wait()? {
                bail!("harmonia-cache exited: {status}; see {}", directory.join("harmonia.log").display());
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        let _ = child.kill().await;
        bail!("harmonia-cache did not start")
    }
    pub(crate) fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
    pub(crate) async fn stop(mut self) {
        let _ = self.child.kill().await;
        let _ = std::fs::remove_file(&self.socket);
    }
}

fn toml_string(value: &str) -> String {
    serde_json::to_string(value).expect("strings serialize")
}

/// Single-quote for the guest's POSIX shell.
pub(crate) fn sh(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

const KEYRING_UNIT: &str = "[Unit]
Description=Demodex VM Secret Service (auto-unlocked; protected by the VM disk)

[Service]
ExecStart=/bin/sh -c 'printf demodex | exec /nix/var/nix/profiles/demodex/bin/gnome-keyring-daemon --foreground --unlock --components=secrets'
Restart=on-failure

[Install]
WantedBy=default.target
";

/// Guest-side setup run over SSH as `worker` after boot. Idempotent.
pub(crate) fn guest_script(config: &EnvironmentConfig, packages: Option<&Path>, cache_key: Option<&str>) -> String {
    let mut script = String::from("set -eu\n");
    if let Some(key) = cache_key {
        // Bases that include /etc/nix/demodex.conf trust the cache for guest-initiated
        // Nix commands too; older bases ignore the file.
        script += &format!(
            "conf=$(printf 'extra-substituters = {CACHE_URL}\\nextra-trusted-public-keys = %s\\n' {})\n\
             if [ \"$(cat /etc/nix/demodex.conf 2>/dev/null)\" != \"$conf\" ]; then printf '%s\\n' \"$conf\" | sudo tee /etc/nix/demodex.conf >/dev/null; sudo systemctl try-restart nix-daemon.service || true; fi\n",
            sh(key)
        );
    } else {
        script += "if [ -e /etc/nix/demodex.conf ]; then sudo rm -f /etc/nix/demodex.conf; sudo systemctl try-restart nix-daemon.service || true; fi\n";
    }
    let mut shares: Vec<_> = config.shares.iter().enumerate().collect();
    shares.sort_by_key(|(_, share)| share.guest.matches('/').count());
    for (index, share) in shares {
        let guest = sh(&share.guest);
        script += &format!(
            "if ! mountpoint -q {guest}; then sudo mkdir -p {guest} && sudo mount -t virtiofs demodex{index} {guest}; fi\n"
        );
    }
    match packages {
        Some(path) => {
            let path = sh(&path.to_string_lossy());
            if let Some(key) = cache_key {
                script += &format!(
                    "sudo nix-store --realise {path} --option substituters {CACHE_URL} --option trusted-public-keys {} >/dev/null\n",
                    sh(key)
                );
            }
            script += &format!(
                "if [ \"$(readlink -f {PROFILE})\" != {path} ]; then sudo nix-env --profile {PROFILE} --set {path}; fi\n\
                 printf 'export PATH={PROFILE}/bin:$PATH\\n' | sudo tee /etc/profile.local >/dev/null\n"
            );
        }
        None => script += &format!("sudo rm -f {PROFILE} /etc/profile.local\n"),
    }
    if config.keyring {
        script += &format!(
            "sudo loginctl enable-linger worker\n\
             mkdir -p ~/.config/systemd/user\n\
             printf '%s' {} > ~/.config/systemd/user/demodex-keyring.service\n\
             export XDG_RUNTIME_DIR=/run/user/$(id -u)\n\
             for i in $(seq 50); do [ -S \"$XDG_RUNTIME_DIR/bus\" ] && break; sleep 0.2; done\n\
             systemctl --user daemon-reload\n\
             systemctl --user enable demodex-keyring.service >/dev/null 2>&1\n\
             systemctl --user restart demodex-keyring.service\n",
            sh(KEYRING_UNIT)
        );
    } else {
        script += "if [ -e ~/.config/systemd/user/demodex-keyring.service ]; then systemctl --user disable --now demodex-keyring.service >/dev/null 2>&1 || true; rm -f ~/.config/systemd/user/demodex-keyring.service; fi\n";
    }
    script
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attributes_are_plain_paths() {
        assert!(valid_attribute("antigravity-cli"));
        assert!(valid_attribute("python3Packages.numpy"));
        assert!(valid_attribute("gtk+3"));
        for bad in ["", "a b", "a;b", "a..b", ".a", "-a", "a/b", "${x}", "a\"b"] {
            assert!(!valid_attribute(bad), "{bad}");
        }
    }

    #[test]
    fn shares_refuse_home_root_and_state() -> Result<()> {
        let home = tempfile::tempdir()?;
        let project = home.path().join("src/project");
        std::fs::create_dir_all(&project)?;
        let state = home.path().join("state");
        std::fs::create_dir_all(&state)?;
        let share = |host: &Path, guest: &str| EnvironmentConfig {
            shares: vec![FolderShare { host: host.to_string_lossy().into(), guest: guest.into(), writable: true }],
            ..Default::default()
        };
        let ok = validate(&share(&project, "/home/worker/src/project/"), home.path(), &state)?;
        assert_eq!(ok.shares[0].guest, "/home/worker/src/project");
        assert!(validate(&share(Path::new("/"), "/mnt/x"), home.path(), &state).is_err());
        assert!(validate(&share(home.path(), "/mnt/x"), home.path(), &state).is_err());
        assert!(validate(&share(&state, "/mnt/x"), home.path(), &state).is_err());
        assert!(validate(&share(&project, "/nix/store/x"), home.path(), &state).is_err());
        assert!(validate(&share(&project, "/home/worker/../x"), home.path(), &state).is_err());
        assert!(validate(&share(&project, "relative"), home.path(), &state).is_err());
        Ok(())
    }

    #[test]
    fn shares_reject_symlink_components() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let real = directory.path().join("real");
        std::fs::create_dir_all(real.join("nested"))?;
        let alias = directory.path().join("alias");
        std::os::unix::fs::symlink(&real, &alias)?;
        reject_share_symlinks(&real.join("nested"))?;
        assert!(reject_share_symlinks(&alias).is_err());
        assert!(reject_share_symlinks(&alias.join("nested")).is_err());
        Ok(())
    }

    #[test]
    fn guest_script_quotes_paths() {
        let config = EnvironmentConfig {
            shares: vec![FolderShare { host: "/x".into(), guest: "/home/worker/it's".into(), writable: false }],
            keyring: true,
            ..Default::default()
        };
        let script = guest_script(&config, Some(Path::new("/nix/store/abc-demodex-vm-packages")), Some("k:1"));
        assert!(script.contains("mountpoint -q '/home/worker/it'\\''s'"));
        assert!(script.contains("demodex-keyring.service"));
        assert!(script.contains("--set '/nix/store/abc-demodex-vm-packages'"));
    }
}
