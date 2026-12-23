//! The real program, in a process of its own on a free port.

#[path = "../../../../tests/log/mod.rs"]
pub mod log;

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{Shutdown, TcpStream},
    path::Path,
    process::{Child, ChildStderr, Command, Stdio},
};

pub const PROGRAM: &str = env!("CARGO_BIN_EXE_payments-server");

pub struct Program {
    pub process: Child,
    pub address: String,
    pub errors: BufReader<ChildStderr>,
}

impl Program {
    pub fn start(database: &Path) -> Self {
        Self::spawn(&mut Command::new(PROGRAM), database)
    }

    pub fn spawn(command: &mut Command, database: &Path) -> Self {
        let mut process = command
            .arg("127.0.0.1:0")
            .arg(database)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut errors = BufReader::new(process.stderr.take().unwrap());
        let mut started = String::new();
        errors.read_line(&mut started).unwrap();
        log::check(&started);
        let address = started.trim().strip_prefix("listening on ").unwrap().into();
        Self {
            process,
            address,
            errors,
        }
    }

    /// Sends everything at once, ends the input and returns all answers.
    pub fn exchange(&self, input: &str) -> String {
        let mut stream = TcpStream::connect(&self.address).unwrap();
        stream.write_all(input.as_bytes()).unwrap();
        stream.shutdown(Shutdown::Write).unwrap();
        let mut answers = String::new();
        stream.read_to_string(&mut answers).unwrap();
        answers
    }

    /// Asks the program to stop. Returns what it wrote to both outputs.
    pub fn stop(mut self) -> (String, String) {
        let id = self.process.id().to_string();
        assert!(Command::new("kill").arg(id).status().unwrap().success());
        let (mut output, mut errors) = (String::new(), String::new());
        let stdout = self.process.stdout.as_mut().unwrap();
        stdout.read_to_string(&mut output).unwrap();
        self.errors.read_to_string(&mut errors).unwrap();
        log::check(&errors);
        assert!(self.process.wait().unwrap().success());
        (output, errors)
    }
}

/// A failed test leaves no program behind.
impl Drop for Program {
    fn drop(&mut self) {
        self.process.kill().ok();
        self.process.wait().ok();
    }
}
