use anyhow::{Context, Result, ensure};
use clap::{Args as ClapArgs, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::process::Command;

#[derive(ClapArgs)]
pub struct Args {
    #[command(subcommand)]
    command: Action,
}
#[derive(Subcommand)]
enum Action {
    /// Create a private copy-on-write disk and SSH identity. Does not boot.
    Create {
        #[arg(long)]
        base: PathBuf,
        #[arg(long)]
        directory: PathBuf,
        #[arg(long, default_value_t = 4096)]
        memory_mib: u32,
        #[arg(long, default_value_t = 2)]
        cpus: u16,
        #[arg(long, default_value_t = 2222)]
        ssh_port: u16,
        /// Isolated permits only forwarded SSH. NAT also permits outbound network access.
        #[arg(long, value_enum, default_value_t=Network::Isolated)]
        network: Network,
    },
    /// Run in the foreground. Ctrl-C stops this VM; disk changes persist.
    Run { directory: PathBuf },
    /// Show the stored VM definition.
    Inspect { directory: PathBuf },
    /// Bridge stdin/stdout to a Unix socket. QEMU runs this per guest connection
    /// to the forwarded host cache address.
    #[command(hide = true)]
    CacheProxy { socket: PathBuf },
}
#[derive(Serialize, Deserialize)]
struct Definition {
    base: PathBuf,
    memory_mib: u32,
    cpus: u16,
    ssh_port: u16,
    network: Network,
    /// Forward 10.0.2.100:80 to `./cache-proxy`, also with isolated networking.
    #[serde(default)]
    cache: bool,
    /// virtiofs shares, exposed to the guest with tags `demodex0`, `demodex1`, ...
    #[serde(default)]
    shares: Vec<Share>,
}
#[derive(Serialize, Deserialize)]
pub(crate) struct Share {
    pub host: PathBuf,
    pub writable: bool,
}

#[derive(Clone, Copy, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
enum Network {
    Isolated,
    Nat,
}

pub async fn execute(args: Args) -> Result<()> {
    match args.command {
        Action::Create {
            base,
            directory,
            memory_mib,
            cpus,
            ssh_port,
            network,
        } => {
            ensure!(
                memory_mib >= 512 && cpus > 0 && ssh_port > 0,
                "invalid VM resources"
            );
            let base = base.canonicalize().context("base image does not exist")?;
            // Fail if the directory already exists, preserving all existing VM state.
            std::fs::create_dir(&directory)
                .context("VM directory must be new and its parent must exist")?;
            std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))?;
            let disk = directory.join("disk.qcow2");
            success(
                Command::new("qemu-img")
                    .args(["create", "-f", "qcow2", "-F", "qcow2", "-b"])
                    .arg(&base)
                    .arg(&disk),
            )
            .await?;
            success(
                Command::new("ssh-keygen")
                    .args(["-q", "-t", "ed25519", "-N", "", "-f"])
                    .arg(directory.join("id_ed25519")),
            )
            .await?;
            let definition = Definition {
                base,
                memory_mib,
                cpus,
                ssh_port,
                network,
                cache: false,
                shares: vec![],
            };
            std::fs::write(
                directory.join("vm.json"),
                serde_json::to_vec_pretty(&definition)?,
            )?;
            println!(
                "Created {}\nRun: demodex vm run {}",
                directory.display(),
                directory.display()
            );
        }
        Action::Inspect { directory } => {
            println!("{}", serde_json::to_string_pretty(&read(&directory)?)?)
        }
        Action::CacheProxy { socket } => {
            let (directory, name) = (
                socket.parent().context("cache socket has no directory")?,
                socket.file_name().and_then(|name| name.to_str()).context("invalid cache socket name")?,
            );
            let sockets = SocketDir::open(directory)?;
            let mut stream = tokio::net::UnixStream::connect(sockets.join(name))
                .await
                .context("host cache is not running")?;
            let mut stdio = tokio::io::join(tokio::io::stdin(), tokio::io::stdout());
            let _ = tokio::io::copy_bidirectional(&mut stdio, &mut stream).await;
        }
        Action::Run { directory } => {
            let definition = read(&directory)?;
            let directory = directory.canonicalize()?;
            let mut helpers = Vec::new();
            for (index, share) in definition.shares.iter().enumerate() {
                helpers.push(virtiofsd(&directory, index, share).await?);
            }
            // Relative fixed filenames avoid QEMU option-string injection from host paths.
            let mut command = Command::new("qemu-system-x86_64");
            // vhost-user devices need guest RAM the helper processes can map; always
            // shared so folders can also be added while the VM runs.
            command.args([
                "-object",
                &format!("memory-backend-memfd,id=mem,size={}M,share=on", definition.memory_mib),
            ]);
            for index in 0..definition.shares.len() {
                command.args([
                    "-chardev",
                    &format!("socket,id=fs{index},path=fs-{index}.sock"),
                    "-device",
                    &format!("vhost-user-fs-pci,chardev=fs{index},tag=demodex{index}"),
                ]);
            }
            // Empty PCIe ports accept hot-added shares.
            for slot in 0..HOTPLUG_PORTS {
                command.args(["-device", &format!("pcie-root-port,id=hp{slot},chassis={}", slot + 1)]);
            }
            let _ = std::fs::remove_file(directory.join("qmp.sock"));
            let _ = std::fs::remove_file(directory.join(CONTROL));
            command.current_dir(&directory).kill_on_drop(true).args([
                "-machine",
                "q35,accel=kvm,memory-backend=mem",
                "-qmp",
                "unix:qmp.sock,server=on,wait=off",
                "-cpu",
                "host",
                "-m",
                &definition.memory_mib.to_string(),
                "-smp",
                &definition.cpus.to_string(),
                "-display",
                "none",
                "-monitor",
                "none",
                "-serial",
                "stdio",
                "-drive",
                "file=disk.qcow2,format=qcow2,if=virtio",
                "-fw_cfg",
                "name=opt/demodex/authorized-key,file=id_ed25519.pub",
                "-netdev",
                &format!(
                    "user,id=net0,restrict={},hostfwd=tcp:127.0.0.1:{}-:22{}",
                    match definition.network {
                        Network::Isolated => "on",
                        Network::Nat => "off",
                    },
                    definition.ssh_port,
                    // Forwarding rules remain available with restrict=on.
                    if definition.cache { ",guestfwd=tcp:10.0.2.100:80-cmd:./cache-proxy" } else { "" }
                ),
                "-device",
                "virtio-net-pci,netdev=net0",
            ]);
            eprintln!(
                "SSH: ssh -i {}/id_ed25519 -p {} worker@127.0.0.1",
                directory.display(),
                definition.ssh_port
            );
            let mut child = command
                .spawn()
                .context("launch QEMU (requires /dev/kvm access)")?;
            let mut terminate =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
            // The daemon adds shares through this private socket; helpers stay
            // owned by this process and end with the VM.
            let sockets = SocketDir::open(&directory)?;
            let control = tokio::net::UnixListener::bind(sockets.join(CONTROL))
                .context("bind VM control socket")?;
            std::fs::set_permissions(directory.join(CONTROL), std::fs::Permissions::from_mode(0o600))?;
            let mut next = definition.shares.len();
            let mut slot = 0;
            loop {
                tokio::select! {
                    status=child.wait()=>{ensure!(status?.success(),"QEMU exited unsuccessfully");break;}
                    signal=tokio::signal::ctrl_c()=>{signal?;let _=child.kill().await;break;}
                    _=terminate.recv()=>{let _=child.kill().await;break;}
                    accepted=control.accept()=>{
                        let Ok((stream, _)) = accepted else { continue };
                        let reply = match hot_add(&directory, &sockets, stream, &mut next, &mut slot, &mut helpers).await {
                            Ok(()) => continue,
                            Err(error) => error,
                        };
                        eprintln!("share hot-add failed: {reply:#}");
                    }
                }
            }
            for mut helper in helpers {
                let _ = helper.kill().await;
            }
        }
    }
    Ok(())
}

pub(crate) const CONTROL: &str = "control.sock";
const HOTPLUG_PORTS: usize = 8;

/// Unix socket addresses are limited to 107 bytes, which per-VM directories
/// under a long data directory exceed. Sockets keep their place in the private
/// VM directory but are addressed through a short `/proc/self/fd/N` alias of
/// an open handle to it (Linux has no connectat/bindat).
pub(crate) struct SocketDir {
    _handle: std::fs::File,
    alias: PathBuf,
}

impl SocketDir {
    pub(crate) fn open(directory: &Path) -> Result<Self> {
        use std::os::fd::AsRawFd;
        let handle = std::fs::File::open(directory)
            .with_context(|| format!("open {}", directory.display()))?;
        ensure!(handle.metadata()?.is_dir(), "{} is not a directory", directory.display());
        let alias = PathBuf::from(format!("/proc/self/fd/{}", handle.as_raw_fd()));
        Ok(Self { _handle: handle, alias })
    }

    /// Short path for `name`, valid while this handle lives.
    pub(crate) fn join(&self, name: &str) -> PathBuf {
        self.alias.join(name)
    }
}

/// Request on the control socket: one JSON line, answered with one JSON line
/// `{"tag": "demodexN"}` or `{"error": "..."}`.
#[derive(Serialize, Deserialize)]
pub(crate) struct AddShare {
    pub host: PathBuf,
    pub writable: bool,
}

async fn hot_add(
    directory: &Path,
    sockets: &SocketDir,
    stream: tokio::net::UnixStream,
    next: &mut usize,
    next_slot: &mut usize,
    helpers: &mut Vec<tokio::process::Child>,
) -> Result<()> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    let (read, mut write) = stream.into_split();
    let mut line = String::new();
    let mut reader = BufReader::new(read.take(64 * 1024));
    tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line))
        .await.context("reading share hot-add request timed out")??;
    let (index, slot) = (*next, *next_slot);
    let result = async {
        let request: AddShare = serde_json::from_str(&line)?;
        ensure!(slot < HOTPLUG_PORTS, "no free hot-plug slot; restart the VM to apply further shares");
        let share = Share { host: request.host, writable: request.writable };
        let helper = virtiofsd(directory, index, &share).await?;
        let mut qmp = tokio::time::timeout(
            Duration::from_secs(5),
            Qmp::connect(&sockets.join("qmp.sock")),
        )
        .await.context("opening QEMU control socket timed out")??;
        // Once QMP can see a socket, an I/O failure may leave an attachment
        // behind. Keep its helper and reserve its IDs until the VM stops.
        helpers.push(helper);
        *next += 1;
        *next_slot += 1;
        tokio::time::timeout(Duration::from_secs(10), async {
            qmp.execute(serde_json::json!({"execute":"chardev-add","arguments":{"id":format!("fs{index}"),
                "backend":{"type":"socket","data":{"addr":{"type":"unix","data":{"path":format!("fs-{index}.sock")}},"server":false}}}}))
                .await?;
            let device = qmp.execute(serde_json::json!({"execute":"device_add","arguments":{"driver":"vhost-user-fs-pci","id":format!("fsdev{index}"),
                "chardev":format!("fs{index}"),"tag":format!("demodex{index}"),"bus":format!("hp{slot}")}}))
                .await;
            if device.is_err() {
                let _ = qmp.execute(serde_json::json!({"execute":"chardev-remove","arguments":{"id":format!("fs{index}")}})).await;
            }
            device
        })
        .await.context("QEMU share attachment timed out; attachment status is unknown")??;
        Ok(format!("demodex{index}"))
    }
    .await;
    let reply = match &result {
        Ok(tag) => serde_json::json!({"tag": tag}),
        Err(error) => serde_json::json!({"error": format!("{error:#}")}),
    };
    tokio::time::timeout(Duration::from_secs(5), write.write_all(format!("{reply}\n").as_bytes()))
        .await.context("writing share hot-add reply timed out")??;
    result.map(|_| ())
}

/// Minimal QMP client: capabilities negotiation, then one command at a time.
struct Qmp {
    reader: tokio::io::BufReader<tokio::net::unix::OwnedReadHalf>,
    writer: tokio::net::unix::OwnedWriteHalf,
}
impl Qmp {
    async fn connect(path: &Path) -> Result<Self> {
        let stream = tokio::net::UnixStream::connect(path).await.context("QEMU control socket unavailable")?;
        let (read, writer) = stream.into_split();
        let mut qmp = Self { reader: tokio::io::BufReader::new(read), writer };
        qmp.line().await?; // greeting
        qmp.execute(serde_json::json!({"execute":"qmp_capabilities"})).await?;
        Ok(qmp)
    }
    async fn line(&mut self) -> Result<serde_json::Value> {
        use tokio::io::AsyncBufReadExt;
        let mut line = String::new();
        ensure!(self.reader.read_line(&mut line).await? > 0, "QEMU closed the control socket");
        Ok(serde_json::from_str(&line)?)
    }
    async fn execute(&mut self, command: serde_json::Value) -> Result<()> {
        use tokio::io::AsyncWriteExt;
        self.writer.write_all(format!("{command}\n").as_bytes()).await?;
        loop {
            let reply = self.line().await?;
            if reply.get("return").is_some() {
                return Ok(());
            }
            if let Some(error) = reply.get("error") {
                anyhow::bail!("QEMU: {}", error["desc"].as_str().unwrap_or("command failed"));
            }
            // Asynchronous events are skipped.
        }
    }
}

/// Ask a running `vm run` to add a share. Returns the guest mount tag.
pub(crate) async fn add_share(directory: &Path, share: &AddShare) -> Result<String> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let sockets = SocketDir::open(directory)?;
    let stream = tokio::net::UnixStream::connect(sockets.join(CONTROL))
        .await
        .context("this VM was started before live shares were supported; restart it once")?;
    let (read, mut write) = stream.into_split();
    write.write_all(format!("{}\n", serde_json::to_string(share)?).as_bytes()).await?;
    let mut line = String::new();
    tokio::time::timeout(std::time::Duration::from_secs(30), BufReader::new(read).read_line(&mut line))
        .await
        .context("adding the share timed out")??;
    let reply: serde_json::Value = serde_json::from_str(&line).context("VM control socket closed")?;
    if let Some(error) = reply["error"].as_str() {
        anyhow::bail!("{error}");
    }
    Ok(reply["tag"].as_str().context("invalid control reply")?.to_string())
}

/// Start an unprivileged virtiofsd for one share and wait for its socket.
async fn virtiofsd(directory: &Path, index: usize, share: &Share) -> Result<tokio::process::Child> {
    crate::vm_provision::reject_share_symlinks(&share.host)?;
    let socket = directory.join(format!("fs-{index}.sock"));
    let _ = std::fs::remove_file(&socket);
    let mut command = Command::new("virtiofsd");
    // Relative socket name: absolute paths can exceed the Unix socket limit.
    command
        .current_dir(directory)
        .arg(format!("--socket-path=fs-{index}.sock"))
        .arg(format!("--shared-dir={}", share.host.display()))
        .arg("--sandbox=namespace")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    if !share.writable {
        command.arg("--readonly");
    }
    // The guest worker is uid 1000 / gid 100; map it to the daemon user.
    let (uid, gid) = (rustix::process::getuid().as_raw(), rustix::process::getgid().as_raw());
    if uid != 1000 {
        command.arg(format!("--translate-uid=map:1000:{uid}:1"));
    }
    if gid != 100 {
        command.arg(format!("--translate-gid=map:100:{gid}:1"));
    }
    let mut child = command.spawn().context("launch virtiofsd (required for VM folder shares)")?;
    for _ in 0..100 {
        if socket.exists() {
            return Ok(child);
        }
        if let Some(status) = child.try_wait()? {
            anyhow::bail!("virtiofsd for {} exited: {status}", share.host.display());
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let _ = child.kill().await;
    anyhow::bail!("virtiofsd for {} did not start", share.host.display())
}
fn read(directory: &Path) -> Result<Definition> {
    Ok(serde_json::from_slice(&std::fs::read(
        directory.join("vm.json"),
    )?)?)
}
async fn success(command: &mut Command) -> Result<()> {
    let status = command.status().await?;
    ensure!(status.success(), "command failed: {command:?}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn sockets_work_in_directories_beyond_the_unix_path_limit() -> Result<()> {
        let root = tempfile::tempdir()?;
        let directory = root.path().join("d".repeat(120));
        std::fs::create_dir(&directory)?;
        assert!(directory.join(CONTROL).as_os_str().len() > 108);
        assert!(tokio::net::UnixListener::bind(directory.join("direct.sock")).is_err());
        let sockets = SocketDir::open(&directory)?;
        let listener = tokio::net::UnixListener::bind(sockets.join(CONTROL))?;
        assert!(directory.join(CONTROL).exists(), "socket stays in the VM directory");
        let client = SocketDir::open(&directory)?;
        let (_stream, accepted) =
            tokio::join!(tokio::net::UnixStream::connect(client.join(CONTROL)), listener.accept());
        accepted?;
        Ok(())
    }
}
