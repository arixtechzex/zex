//! Helpers for the tests that run whole sessions.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::sync::mpsc::{Receiver, Sender};

/// The reading end of a pipe between two threads.
pub struct End(Receiver<Vec<u8>>, VecDeque<u8>);

impl End {
    pub fn new(from: Receiver<Vec<u8>>) -> End {
        End(from, VecDeque::new())
    }
}

impl Read for End {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        while self.1.is_empty() {
            match self.0.recv() {
                Ok(v) => self.1.extend(v),
                Err(_) => return Ok(0),
            }
        }
        self.1.read(b)
    }
}

pub struct Start(pub Sender<Vec<u8>>);

impl Write for Start {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        let _ = self.0.send(b.to_vec());
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
