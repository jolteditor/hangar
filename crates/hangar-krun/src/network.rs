//! The machine's network: `gvproxy`, which makes the machine's connections with this computer's own.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use hangar_bay::machine::{ADDRESS, GATEWAY};

/// Where `gvproxy` takes the machine's packets.
pub const SOCKET: &str = "network.sock";

/// The machine's hardware address.
pub const HARDWARE_ADDRESS: [u8; 6] = [0x5a, 0x94, 0xef, 0xe4, 0x0c, 0xee];

const CONFIGURATION: &str = "network.yaml";
const LOG: &str = "network.log";
const TOKEN: &str = "network.token";

const TIME_TO_START: Duration = Duration::from_secs(10);

/// Starts it, for the machine in this folder, which is the current one. It ends with this process, however that ends.
pub fn start(program: &Path, folder: &Path) -> Result<()> {
    let hardware_address = HARDWARE_ADDRESS.map(|byte| format!("{byte:02x}")).join(":");
    let network = GATEWAY.rsplit_once('.').context("The gateway has no address")?.0;
    // Unless it is told another place for `hostIP`, that leads to the services which listen only for programs on this
    // computer. 192.0.2.1 is an address that nothing has.
    let configuration = format!(
        "stack:
  mtu: 1500
  subnet: {network}.0/24
  gatewayIP: {GATEWAY}
  gatewayMacAddress: 5a:94:ef:e4:0c:dd
  hostIP: {network}.254
  nat:
    {network}.254: 192.0.2.1
  dhcpStaticLeases:
    {ADDRESS}: {hardware_address}
"
    );
    fs::write(CONFIGURATION, configuration)?;
    // The gateway takes requests from the machine, such as to open ports on this computer. It needs a token for that, which nobody
    // is told.
    let _ = fs::remove_file(TOKEN);
    let mut token = [0; 32];
    File::open("/dev/urandom")?.read_exact(&mut token)?;
    let token: String = token.iter().map(|byte| format!("{byte:02x}")).collect();
    File::options().write(true).create_new(true).mode(0o600).open(TOKEN)?.write_all(token.as_bytes())?;
    let mut shell = Command::new("/bin/sh")
        // The shell's input ends with this process.
        .args(["-c", r#""$@" & read -r _; kill $! 2> /dev/null"#, "sh"])
        .arg(program)
        .args([
            "-config",
            CONFIGURATION,
            "-listen-vfkit",
            &format!("unixgram://{}/{SOCKET}", folder.display()),
            "-log-file",
            LOG,
            "-api-token-file",
            TOKEN,
        ])
        .stdin(Stdio::piped())
        .spawn()
        .context("Couldn't run /bin/sh")?;
    std::mem::forget(shell.stdin.take());
    let start = Instant::now();
    while !Path::new(SOCKET).exists() {
        if start.elapsed() > TIME_TO_START {
            bail!("The network didn't start. {}", fs::read_to_string(LOG).unwrap_or_default());
        }
        thread::sleep(Duration::from_millis(1));
    }
    Ok(())
}
