use fuel_core_poa::{
    ports::WaitForReadySignal,
    service::SharedState as PoASharedState,
};
use std::sync::{
    Arc,
    atomic::{
        AtomicBool,
        Ordering,
    },
};

#[derive(Clone)]
pub struct ReadySignal {
    notifier: Arc<tokio::sync::Notify>,
    is_ready: Arc<AtomicBool>,
}

impl WaitForReadySignal for ReadySignal {
    async fn wait_for_ready_signal(&self) {
        self.notifier.notified().await;
    }
}

impl ReadySignal {
    pub fn new() -> Self {
        Self {
            notifier: Arc::new(tokio::sync::Notify::new()),
            is_ready: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn send_ready_signal(&self) {
        self.is_ready.store(true, Ordering::Release);
        self.notifier.notify_one();
    }

    pub fn is_ready(&self) -> bool {
        self.is_ready.load(Ordering::Acquire)
    }
}

impl Default for ReadySignal {
    fn default() -> Self {
        Self::new()
    }
}

/// Bundle for `/v1/ready`: services-started flag plus optional PoA readiness.
/// PoA owns Ready via `SyncTask` (`height_gap_is_ready` + `time_until_synced`).
#[derive(Clone)]
pub struct Readiness {
    services_started: ReadySignal,
    off_chain_indexer_ready: ReadySignal,
    /// Report ready while the off-chain database is still catching up.
    ready_during_off_chain_catch_up: bool,
    poa: Option<PoASharedState>,
}

impl Readiness {
    pub fn new(
        services_started: ReadySignal,
        off_chain_indexer_ready: ReadySignal,
        ready_during_off_chain_catch_up: bool,
        poa: Option<PoASharedState>,
    ) -> Self {
        Self {
            services_started,
            off_chain_indexer_ready,
            ready_during_off_chain_catch_up,
            poa,
        }
    }

    pub fn services_started(&self) -> bool {
        self.services_started.is_ready()
    }

    pub fn off_chain_indexer_ready(&self) -> bool {
        self.off_chain_indexer_ready.is_ready()
    }

    pub fn ready_during_off_chain_catch_up(&self) -> bool {
        self.ready_during_off_chain_catch_up
    }

    pub fn poa_enabled(&self) -> bool {
        self.poa.is_some()
    }

    /// `true` when PoA is disabled, or when PoA reports Ready.
    pub async fn poa_ready(&self) -> bool {
        match &self.poa {
            Some(poa) => poa.is_ready().await,
            None => true,
        }
    }

    pub async fn is_ready(&self) -> bool {
        self.services_started()
            && (self.off_chain_indexer_ready() || self.ready_during_off_chain_catch_up())
            && self.poa_ready().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_ready_is_false_before_send_ready_signal_and_true_after() {
        let signal = ReadySignal::new();

        assert!(!signal.is_ready());

        signal.send_ready_signal();

        assert!(signal.is_ready());
    }

    #[tokio::test]
    async fn readiness_poa_disabled_is_ready_once_services_started() {
        let signal = ReadySignal::new();
        let off_chain = ReadySignal::new();
        off_chain.send_ready_signal();
        let readiness = Readiness::new(signal.clone(), off_chain, false, None);

        assert!(!readiness.is_ready().await);
        signal.send_ready_signal();
        assert!(readiness.is_ready().await);
        assert!(!readiness.poa_enabled());
        assert!(readiness.poa_ready().await);
    }

    #[tokio::test]
    async fn is_ready_waits_for_off_chain_indexer_by_default() {
        // Given
        let started = ReadySignal::new();
        let off_chain = ReadySignal::new();
        let readiness = Readiness::new(started.clone(), off_chain.clone(), false, None);

        // When
        started.send_ready_signal();
        let ready_during_catch_up = readiness.is_ready().await;
        off_chain.send_ready_signal();
        let ready_after_catch_up = readiness.is_ready().await;

        // Then
        assert!(!ready_during_catch_up);
        assert!(ready_after_catch_up);
    }

    #[tokio::test]
    async fn is_ready_does_not_wait_for_off_chain_indexer_when_allowed() {
        // Given
        let started = ReadySignal::new();
        let readiness = Readiness::new(started.clone(), ReadySignal::new(), true, None);

        // When
        let ready_before_start = readiness.is_ready().await;
        started.send_ready_signal();
        let ready_during_catch_up = readiness.is_ready().await;

        // Then
        assert!(!ready_before_start);
        assert!(ready_during_catch_up);
        assert!(!readiness.off_chain_indexer_ready());
    }
}
