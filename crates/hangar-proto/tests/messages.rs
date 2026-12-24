use std::io::{self, Cursor, ErrorKind, Read, Write};

use hangar_proto::{
    Change, EnvironmentInfo, EnvironmentStatus, Install, Limits, Link, MAX_PAYLOAD, Message, Reply, Request, Run, Signal, Size, Terminal,
    TerminalInfo, introduce, meet,
};

#[test]
fn every_message_is_read_as_it_was_written() {
    let size = Size { columns: 120, rows: 40 };
    let messages = [
        Message::Ready,
        Message::Request(Request::Install(Install {
            layers: vec![1024, 512],
            scripts: vec![("Finishing".into(), "true".into())],
            variables: vec!["NAME=value".into()],
            name_server: "192.0.2.1".into(),
        })),
        Message::Request(Request::PowerOff),
        Message::Request(Request::Run(Run {
            environment: Some("api".into()),
            command: vec!["echo".into(), "two words".into()],
            folder: Some("/src".into()),
            variables: vec![("TERM".into(), "xterm-256color".into())],
            size: Some(size),
        })),
        Message::Request(Request::Terminal(Terminal {
            environment: None,
            name: Some("build".into()),
            folder: None,
            variables: vec![],
            size,
        })),
        Message::Request(Request::Terminals { environment: None }),
        Message::Request(Request::CloseTerminal { environment: Some("api".into()), name: "build".into() }),
        Message::Request(Request::Forward { environment: "api".into() }),
        Message::Link(7, Link::Open(3000)),
        Message::Link(7, Link::Data(vec![0, 255])),
        Message::Link(u32::MAX, Link::Taken(70_000)),
        Message::Link(7, Link::End),
        Message::Link(7, Link::Closed("Nothing answers".into())),
        Message::Request(Request::Environments),
        Message::Request(Request::CreateEnvironment { name: "api".into(), folder: "src/api".into() }),
        Message::Request(Request::ChangeEnvironment { name: "api".into(), change: Change::Freeze }),
        Message::Reply(Reply::Started { terminal: None }),
        Message::Reply(Reply::Terminals(vec![TerminalInfo { name: "1".into(), title: "vim".into(), started: 1_800_000_000, clients: 2 }])),
        Message::Reply(Reply::Environments(vec![EnvironmentInfo {
            name: "api".into(),
            folder: "/home/dev/src/api".into(),
            status: EnvironmentStatus::Frozen,
            created: 1_800_000_000,
            limits: Limits { memory: Some(1 << 33), processors: Some(1.5) },
        }])),
        Message::Reply(Reply::Progress("Downloading Docker".into())),
        Message::Reply(Reply::Done),
        Message::Reply(Reply::Failed("No".into())),
        Message::Input(vec![0, 255, 10]),
        Message::Input(vec![]),
        Message::InputEnd,
        Message::Taken(70_000),
        Message::Resize(size),
        Message::Signal(Signal::Interrupt),
        Message::Output(vec![7; MAX_PAYLOAD]),
        Message::ErrorOutput(b"oops".to_vec()),
        Message::Exit(-1),
        Message::Exit(130),
    ];
    let mut stream = vec![];
    for message in &messages {
        message.write(&mut stream).unwrap();
    }
    let mut stream = stream.as_slice();
    for message in messages {
        assert_eq!(Message::read(&mut stream).unwrap(), Some(message));
    }
    assert_eq!(Message::read(&mut stream).unwrap(), None);
}

#[test]
fn a_stream_that_ends_within_a_message_is_an_error() {
    let mut stream = vec![];
    Message::Output(b"hello".to_vec()).write(&mut stream).unwrap();
    for length in 1..stream.len() {
        assert_eq!(Message::read(&mut &stream[..length]).unwrap_err().kind(), ErrorKind::UnexpectedEof, "after {length} bytes");
    }
}

#[test]
fn what_is_no_message_is_an_error() {
    let too_long = [&b"o"[..], &(MAX_PAYLOAD as u32 + 1).to_be_bytes()].concat();
    for stream in [&b"?\0\0\0\0"[..], b"q\0\0\0\x02{}", b"x\0\0\0\x01\0", &too_long] {
        assert_eq!(Message::read(&mut &stream[..]).unwrap_err().kind(), ErrorKind::InvalidData, "{stream:?}");
    }
}

#[test]
fn a_message_too_long_to_be_read_is_not_written() {
    let mut stream = vec![];
    assert!(Message::Output(vec![0; MAX_PAYLOAD + 1]).write(&mut stream).is_err());
    assert!(stream.is_empty());
}

/// What both sides of an introduction say, byte by byte: a box may have been started by another version of Hangar.
#[test]
fn an_introduction_stays_the_same() {
    let talk = |sent: &[u8], has: bool| {
        let mut kept = None;
        let mut connection = Recorded { incoming: Cursor::new(sent.to_vec()), outgoing: vec![] };
        let id = meet(
            &mut connection,
            |id| has && id == "0abc",
            |id, program| {
                kept = Some((id.to_owned(), program.to_vec()));
                Ok(())
            },
        );
        (id.ok(), connection.outgoing, kept)
    };
    assert_eq!(talk(b"0abc\nrest", true), (Some("0abc".into()), b"+".to_vec(), None));
    let agent = b"0abc\n\x05\0\0\0\0\0\0\0agentrest";
    assert_eq!(talk(agent, false), (Some("0abc".into()), b"?".to_vec(), Some(("0abc".into(), b"agent".to_vec()))));
    assert_eq!(talk(b"../../x\n", false), (None, vec![], None));

    let mut connection = Recorded { incoming: Cursor::new(b"?".to_vec()), outgoing: vec![] };
    introduce(&mut connection, "0abc", b"agent").unwrap();
    assert_eq!(connection.outgoing, &agent[..agent.len() - 4]);
    let mut connection = Recorded { incoming: Cursor::new(b"+".to_vec()), outgoing: vec![] };
    introduce(&mut connection, "0abc", b"agent").unwrap();
    assert_eq!(connection.outgoing, b"0abc\n");
}

struct Recorded {
    incoming: Cursor<Vec<u8>>,
    outgoing: Vec<u8>,
}

impl Read for Recorded {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.incoming.read(buffer)
    }
}

impl Write for Recorded {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.outgoing.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
