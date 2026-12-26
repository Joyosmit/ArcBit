//! Async Tokio runtime bridge connecting `arcbit-gui` to `arcbit-core::SessionManager`.

use arcbit_core::{start_session, EngineCommand, EngineSnapshot, RepaintCallback, SessionConfig, SessionHandle};
use std::path::PathBuf;
use std::sync::Arc;

pub struct EngineBridge {
    runtime: tokio::runtime::Runtime,
    handle: SessionHandle,
}

impl EngineBridge {
    pub fn start(
        data_dir: Option<PathBuf>,
        override_config: Option<SessionConfig>,
        repaint: Option<RepaintCallback>,
    ) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .thread_name("arcbit-engine")
            .build()
            .expect("failed to start tokio runtime");

        let handle = runtime
            .block_on(start_session(data_dir, override_config, repaint))
            .expect("failed to start ArcBit session");

        Self { runtime, handle }
    }

    pub fn send(&self, cmd: EngineCommand) {
        self.handle.send(cmd);
    }

    pub fn snapshot(&self) -> Arc<EngineSnapshot> {
        self.handle.snapshot()
    }

    pub fn listen_port(&self) -> u16 {
        self.handle.listen_port()
    }

    pub fn shutdown(&self) {
        self.runtime.block_on(self.handle.shutdown());
    }
}
