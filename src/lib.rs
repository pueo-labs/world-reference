#![forbid(unsafe_code)]
//! One synthetic shoreline. The caller supplies a trusted session role.
pub mod glb;
pub mod pipeline;
pub mod providers;
mod signal;
pub use signal::{Bounds, SignalView};

use std::fs::OpenOptions;
use std::io::{self, Read, Write};
use std::path::Path;

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Visitor {
    Builder,
    Operator,
    Observer,
}
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Action {
    Place,
    Toggle,
}
impl Visitor {
    fn permits(self, action: Action) -> bool {
        matches!(
            (self, action),
            (Self::Builder, _) | (Self::Operator, Action::Toggle)
        )
    }
}
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct Edit {
    pub id: u64,
    pub expected: u64,
    pub action: Action,
}
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct Receipt {
    pub author: Visitor,
    pub edit: Edit,
    pub revision: u64,
    pub lit: bool,
}
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Refusal {
    Forbidden,
    Conflict,
    ReusedId,
    Full,
}

const LIMIT: usize = 1024;
#[derive(Debug, Default)]
pub struct Shoreline {
    history: Vec<Receipt>,
}

impl Shoreline {
    pub fn placement(&self) -> Option<Receipt> {
        self.history.first().copied()
    }

    pub fn current(&self) -> Option<Receipt> {
        self.history.last().copied()
    }

    pub fn receipt(&self, author: Visitor, id: u64) -> Option<Receipt> {
        self.history
            .iter()
            .find(|r| r.author == author && r.edit.id == id)
            .copied()
    }

    /// The same operation ID may be retried only with identical input.
    pub fn preview(&self, author: Visitor, edit: Edit) -> Result<Receipt, Refusal> {
        if let Some(old) = self.receipt(author, edit.id) {
            return if old.edit == edit {
                Ok(old)
            } else {
                Err(Refusal::ReusedId)
            };
        }
        let current = self.current();
        let revision = current.map_or(0, |r| r.revision);
        if !author.permits(edit.action) {
            return Err(Refusal::Forbidden);
        }
        if edit.expected != revision || (edit.action == Action::Place) != current.is_none() {
            return Err(Refusal::Conflict);
        }
        if self.history.len() >= LIMIT {
            return Err(Refusal::Full);
        }
        Ok(Receipt {
            author,
            edit,
            revision: revision + 1,
            lit: current.is_some_and(|r| !r.lit),
        })
    }
    pub fn commit(&mut self, author: Visitor, edit: Edit) -> Result<Receipt, Refusal> {
        let r = self.preview(author, edit)?;
        if r.revision > self.history.len() as u64 {
            self.history.push(r);
        }
        Ok(r)
    }

    /// Export to a new private fixture file. Never overwrite a prior checkpoint.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
        file.write_all(b"shore-v1")?;
        file.write_all(&(self.history.len() as u64).to_le_bytes())?;
        for r in &self.history {
            file.write_all(&[
                match r.author {
                    Visitor::Builder => 1,
                    Visitor::Operator => 2,
                    Visitor::Observer => unreachable!(),
                },
                match r.edit.action {
                    Action::Place => 1,
                    Action::Toggle => 2,
                },
            ])?;
            file.write_all(&r.edit.id.to_le_bytes())?;
        }
        file.sync_all()
    }

    /// Replay trusted fixture checkpoints through the same rules as live edits.
    pub fn restore(path: &Path) -> io::Result<Self> {
        Self::replay(std::fs::File::open(path)?)
    }

    fn replay(source: impl Read) -> io::Result<Self> {
        // One fixed header and at most LIMIT tag pairs and operation IDs.
        // Never size an allocation from the checkpoint's declared count.
        let mut file = io::BufReader::with_capacity(16 + 10 * LIMIT, source);
        let mut header = [0; 8];
        file.read_exact(&mut header)?;
        let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid shoreline checkpoint");
        if &header != b"shore-v1" {
            return Err(invalid());
        }
        let mut word = [0; 8];
        file.read_exact(&mut word)?;
        let count = u64::from_le_bytes(word);
        if count > LIMIT as u64 {
            return Err(invalid());
        }
        let mut world = Self::default();
        for expected in 0..count {
            let mut tags = [0; 2];
            file.read_exact(&mut tags)?;
            let author = match tags[0] {
                1 => Visitor::Builder,
                2 => Visitor::Operator,
                _ => return Err(invalid()),
            };
            let action = match tags[1] {
                1 => Action::Place,
                2 => Action::Toggle,
                _ => return Err(invalid()),
            };
            file.read_exact(&mut word)?;
            world
                .commit(
                    author,
                    Edit {
                        id: u64::from_le_bytes(word),
                        expected,
                        action,
                    },
                )
                .map_err(|_| invalid())?;
        }
        if file.read(&mut word)? != 0 {
            return Err(invalid());
        }
        Ok(world)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Source<'a> {
        bytes: &'a [u8],
        max_read: usize,
        calls: usize,
    }

    impl Read for Source<'_> {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            self.calls += 1;
            let limit = self.max_read.min(out.len());
            self.bytes.read(&mut out[..limit])
        }
    }

    #[test]
    fn full_replay_batches_reads_and_still_checks_the_end() {
        let mut data = b"shore-v1".to_vec();
        data.extend((LIMIT as u64).to_le_bytes());
        for id in 0..LIMIT as u64 {
            data.extend(if id == 0 { [1, 1] } else { [2, 2] });
            data.extend(id.to_le_bytes());
        }

        let mut source = Source {
            bytes: &data,
            max_read: usize::MAX,
            calls: 0,
        };
        let restored = Shoreline::replay(&mut source).unwrap();
        assert_eq!(source.calls, 2, "payload and EOF probe");
        assert_eq!(restored.current().unwrap().revision, LIMIT as u64);

        let short = Source {
            bytes: &data,
            max_read: 3,
            calls: 0,
        };
        assert_eq!(Shoreline::replay(short).unwrap().history, restored.history);
        data.push(1);
        assert_eq!(
            Shoreline::replay(data.as_slice()).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
}
