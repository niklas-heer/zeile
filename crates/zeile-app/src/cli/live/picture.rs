//! Pictures of a module, drawn in this process and not in the editor.
//!
//! Drawing runs on a thread that starts with the first picture and ends some time after the
//! last, so an agent that never looks costs no graphics memory, and trouble with a driver
//! costs a picture and not the session.

use std::fmt::Write as _;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use zeile_protocol::live::{LiveModule, LivePicture};
use zeile_ui_rune::{Painter, Picture, PictureLook, SurfaceItem};

use super::{plain, shorten};

/// The first picture starts the graphics driver, which can take seconds.
const DRAW_WAIT: Duration = Duration::from_secs(15);
/// How long the driver stays loaded for the next picture.
const IDLE: Duration = Duration::from_secs(120);
/// Nested panels need more than a thread gets by default.
const STACK: usize = 16 * 1024 * 1024;

struct Job {
    module: Box<LiveModule>,
    reply: mpsc::Sender<Result<Picture, String>>,
}

#[derive(Default)]
pub(super) struct Studio {
    jobs: Option<mpsc::Sender<Job>>,
    /// Why this computer cannot draw. Trying again would only take time.
    unable: Option<String>,
}

impl Studio {
    /// Draws `module` from an answer to `LiveRequest::Picture`.
    ///
    /// # Errors
    /// With the reason, to read after "There is no picture:".
    pub(super) fn draw(&mut self, module: &LiveModule) -> Result<Picture, String> {
        if let Some(why) = &self.unable {
            return Err(why.clone());
        }
        if module.picture.is_none() {
            return Err("Zeile sent nothing to draw.".into());
        }
        let (reply, drawn) = mpsc::channel();
        let mut job = Job {
            module: Box::new(module.clone()),
            reply,
        };
        // The thread may just have ended for want of work.
        if let Some(jobs) = &self.jobs {
            match jobs.send(job) {
                Ok(()) => return self.wait(&drawn),
                Err(back) => job = back.0,
            }
        }
        let (jobs, waiting) = mpsc::channel();
        let started = std::thread::Builder::new()
            .name("live-pictures".into())
            .stack_size(STACK)
            .spawn(move || work(&waiting));
        if let Err(e) = started {
            return Err(format!("{e}."));
        }
        let _ = jobs.send(job);
        self.jobs = Some(jobs);
        self.wait(&drawn)
    }

    fn wait(&mut self, drawn: &mpsc::Receiver<Result<Picture, String>>) -> Result<Picture, String> {
        match drawn.recv_timeout(DRAW_WAIT) {
            Ok(Err(why)) if why.starts_with(NO_ADAPTER) => {
                self.unable = Some(why.clone());
                Err(why)
            }
            Ok(result) => result,
            Err(RecvTimeoutError::Timeout) => {
                self.jobs = None;
                let why = "drawing takes too long on this computer.".to_owned();
                self.unable = Some(why.clone());
                Err(why)
            }
            Err(RecvTimeoutError::Disconnected) => {
                self.jobs = None;
                Err("drawing it failed.".into())
            }
        }
    }
}

const NO_ADAPTER: &str = "this computer has no graphics adapter that Zeile can use here";

fn work(jobs: &mpsc::Receiver<Job>) {
    let mut painter = None;
    while let Ok(job) = jobs.recv_timeout(IDLE) {
        let result = match &mut painter {
            Some(painter) => paint(painter, &job.module),
            None => match Painter::new() {
                Ok(new) => paint(painter.insert(new), &job.module),
                Err(e) => Err(format!("{NO_ADAPTER} ({}).", plain(&shorten(&e, 200)))),
            },
        };
        let _ = job.reply.send(result);
        if painter.is_none() {
            return;
        }
    }
}

fn paint(painter: &mut Painter, module: &LiveModule) -> Result<Picture, String> {
    let picture = module.picture.as_ref().ok_or("nothing to draw.")?;
    let look: PictureLook = serde_json::from_value(picture.look.clone())
        .map_err(|_| "this program and the running Zeile are different versions.")?;
    painter
        .paint(&module.name, &module.place, picture, &look)
        .map_err(|e| format!("{}.", plain(&shorten(&e, 200))))
}

/// What a picture cannot say itself.
pub(super) fn caption(drawn: &Picture, picture: &LivePicture) -> String {
    let mut text = format!("In the picture, 1 point is {:.2} pixels.", drawn.scale);
    if picture.panel.is_some() && !picture.on_screen {
        text.push_str(
            " The panel is not in the main window now, so it is drawn at its usual size.",
        );
    }
    if let Some(fold) = drawn.fold {
        let _ = write!(
            text,
            " The person sees the first {fold:.0} points of the panel and has to scroll for the \
             rest."
        );
    }
    if drawn.goes_on {
        text.push_str(" The panel goes on below the picture.");
    }
    let menu = |s: &&zeile_protocol::Surface| s.slot == SurfaceItem::CONTEXT;
    if picture.surfaces.iter().any(|s| menu(&s)) {
        text.push_str(" Entries in the context menu are not in the picture.");
    }
    text
}
