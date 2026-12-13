//! two pipes that coordinate the container process across `fork`.
//!
//! the parent releases the child once cgroup limits are in place. the child then reports
//! whether its command started: a successful exec closes the child's end without writing
//! anything, while a setup failure writes a byte first.

use std::io::{self, PipeReader, PipeWriter, Read, Write};

use anyhow::{Context, Result, ensure};

pub struct Parent {
    release: PipeWriter,
    startup: PipeReader,
}

pub struct Child {
    release: PipeReader,
    startup: PipeWriter,
}

/// create both halves before forking. each process must drop the half it doesn't use,
/// otherwise the other side never sees end of file.
pub fn pair() -> io::Result<(Parent, Child)> {
    let (release_reader, release_writer) = io::pipe()?;
    let (startup_reader, startup_writer) = io::pipe()?;
    let parent = Parent {
        release: release_writer,
        startup: startup_reader,
    };
    let child = Child {
        release: release_reader,
        startup: startup_writer,
    };
    Ok((parent, child))
}

impl Parent {
    /// releases the child and waits until it has exec'd its command.
    /// dropping a `Parent` without calling this makes the child exit.
    pub fn start_child(self) -> Result<()> {
        let Parent {
            mut release,
            mut startup,
        } = self;
        release.write_all(&[1]).context("releasing child")?;
        let mut failure = Vec::new();
        startup
            .read_to_end(&mut failure)
            .context("waiting for container startup")?;
        ensure!(failure.is_empty(), "container command failed to start");
        Ok(())
    }
}

impl Child {
    /// blocks until the parent calls `start_child`. errors if the parent dropped its half instead.
    pub fn wait_for_release(&mut self) -> io::Result<()> {
        self.release.read_exact(&mut [0])
    }

    /// called when setup fails before exec. a failed write means the parent is already gone.
    pub fn report_failure(mut self) {
        let _ = self.startup.write_all(&[1]);
    }
}
