use super::{Envelope, ExecuteProxyError, proto};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[derive(Clone, Default)]
pub(super) struct Shutdown(Arc<AtomicBool>);

impl Shutdown {
    pub(super) fn observe(&self, frame: &[u8]) {
        // Shutdown has an empty payload. Avoid decoding large forwarded buffers.
        if frame.len() <= 64
            && matches!(
                Envelope::decode_from_slice(frame)
                    .ok()
                    .and_then(|message| message.payload),
                Some(proto::envelope::Payload::ShutdownRemoteServer(_))
            )
        {
            self.0.store(true, Ordering::Release);
        }
    }

    pub(super) fn expected_close(&self, error: &ExecuteProxyError) -> bool {
        // The server can close either output before the shutdown Ack reaches the proxy.
        let (ExecuteProxyError::StdoutTask(error) | ExecuteProxyError::StderrTask(error)) = error
        else {
            return false;
        };
        self.0.load(Ordering::Acquire)
            && error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == std::io::ErrorKind::UnexpectedEof)
    }
}
