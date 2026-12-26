//! Stands in where there are no Unix sockets, such as Windows. Everything fails with the
//! same plain sentence.

use std::convert::Infallible;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::Duration;

use zeile_protocol::live::{LiveAnswer, LiveReply, LiveRequest};

use super::{LiveClientError, LiveConn, LiveEvent, LiveInstance};
use crate::Waker;

const MESSAGE: &str = "Live sessions are not supported on this system yet";

fn unsupported<T>() -> io::Result<T> {
    Err(io::Error::new(ErrorKind::Unsupported, MESSAGE))
}

pub fn live_runtime_dir() -> io::Result<PathBuf> {
    unsupported()
}

pub fn live_instances(_dir: &Path) -> Vec<LiveInstance> {
    Vec::new()
}

pub fn live_secret() -> io::Result<String> {
    unsupported()
}

pub fn live_key(_path: &Path) -> io::Result<String> {
    unsupported()
}

pub(crate) struct KeySocket(Infallible);

impl KeySocket {
    pub(crate) fn open(_path: &Path, _token: String) -> io::Result<Self> {
        unsupported()
    }
}

pub struct LiveServer(Infallible);

impl LiveServer {
    pub fn start(_dir: &Path, _root: &Path, _version: &str, _waker: Waker) -> io::Result<Self> {
        unsupported()
    }

    pub fn socket(&self) -> &Path {
        match self.0 {}
    }

    pub fn set_root(&self, _root: &Path) {
        match self.0 {}
    }

    pub fn try_recv(&self) -> Option<LiveEvent> {
        match self.0 {}
    }

    pub fn reply(&self, _conn: LiveConn, _reply: LiveReply) -> bool {
        match self.0 {}
    }

    pub fn close(&self, _conn: LiveConn) {
        match self.0 {}
    }

    pub fn peer_pid(&self, _conn: LiveConn) -> Option<u32> {
        match self.0 {}
    }
}

pub struct LiveClient(Infallible);

impl LiveClient {
    pub fn connect(_socket: &Path) -> Result<Self, LiveClientError> {
        Err(LiveClientError::NoEditor(MESSAGE.into()))
    }

    pub fn send(&mut self, _request: LiveRequest) -> Result<u64, LiveClientError> {
        match self.0 {}
    }

    pub fn wait(&mut self, _id: u64, _timeout: Duration) -> Result<LiveAnswer, LiveClientError> {
        match self.0 {}
    }

    pub fn call(
        &mut self,
        _request: LiveRequest,
        _timeout: Duration,
    ) -> Result<LiveAnswer, LiveClientError> {
        match self.0 {}
    }
}
