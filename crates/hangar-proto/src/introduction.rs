//! How a connection to a VM bay gets to the agent that the command brings.
//!
//! The bay may have been started by another version of Hangar, so this must stay as it is. The command
//! says which agent it wants, by ID, on a line. The bay answers with [`HAS`] or [`NEEDS`]. In the second case
//! the command sends the agent: its size, as 8 bytes from the lowest, and the program.

use std::io::{self, Error, ErrorKind, Read, Write};

const HAS: u8 = b'+';
const NEEDS: u8 = b'?';

/// The most bytes of an agent.
const MAX_SIZE: u64 = 1 << 30;

/// The command's part. The agent then has the connection.
pub fn introduce(connection: &mut (impl Read + Write), id: &str, program: &[u8]) -> io::Result<()> {
    connection.write_all(format!("{id}\n").as_bytes())?;
    let mut answer = [0];
    connection.read_exact(&mut answer)?;
    match answer[0] {
        HAS => Ok(()),
        NEEDS => {
            connection.write_all(&(program.len() as u64).to_le_bytes())?;
            connection.write_all(program)
        }
        _ => Err(Error::new(ErrorKind::InvalidData, "Unexpected answer to an introduction")),
    }
}

/// The bay's part. Reads nothing that is for the agent. The agent, if it is new, goes to `keep`.
pub fn meet(
    connection: &mut (impl Read + Write),
    has: impl FnOnce(&str) -> bool,
    keep: impl FnOnce(&str, &[u8]) -> io::Result<()>,
) -> io::Result<String> {
    let mut id = String::new();
    loop {
        let mut byte = [0];
        connection.read_exact(&mut byte)?;
        match byte[0] {
            b'\n' => break,
            // It becomes part of a path.
            byte if byte.is_ascii_alphanumeric() && id.len() < 64 => id.push(byte.into()),
            _ => return Err(Error::new(ErrorKind::InvalidData, "This isn't the hangar command")),
        }
    }
    if has(&id) {
        connection.write_all(&[HAS])?;
        return Ok(id);
    }
    connection.write_all(&[NEEDS])?;
    let mut size = [0; 8];
    connection.read_exact(&mut size)?;
    let size = u64::from_le_bytes(size);
    if size > MAX_SIZE {
        return Err(Error::new(ErrorKind::InvalidData, "The agent is too large"));
    }
    let mut program = vec![0; size as usize];
    connection.read_exact(&mut program)?;
    keep(&id, &program)?;
    Ok(id)
}
