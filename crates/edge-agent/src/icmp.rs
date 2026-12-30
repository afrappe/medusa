use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use surge_ping::{Client, Config, PingIdentifier, PingSequence, ICMP};

/// Abstraction for native ICMP reachability probing invoked by WASM plugins via `host::icmp-ping`.
pub trait IcmpProber: Send + Sync {
    /// Sends an ICMP echo request to `target_ip` with `timeout`, returning RTT in milliseconds.
    fn ping(&self, target_ip: IpAddr, timeout: Duration) -> Result<u32, String>;
}

/// Production ICMP prober backed by `surge-ping` using native OS sockets (no WMI or subprocesses).
#[derive(Debug, Default)]
pub struct SurgeIcmpProber {
    sequence: AtomicU16,
}

impl SurgeIcmpProber {
    pub fn new() -> Self {
        Self {
            sequence: AtomicU16::new(1),
        }
    }

    async fn ping_async(&self, target_ip: IpAddr, timeout: Duration) -> Result<u32, String> {
        let kind = match target_ip {
            IpAddr::V4(_) => ICMP::V4,
            IpAddr::V6(_) => ICMP::V6,
        };
        let config = Config::builder().kind(kind).build();
        let client = Client::new(&config).map_err(|err| format!("icmp socket error: {err}"))?;

        let seq = self.sequence.fetch_add(1, Ordering::Relaxed);
        let ident = PingIdentifier(u16::try_from(std::process::id() & 0xFFFF).unwrap_or(1));
        let mut pinger = client.pinger(target_ip, ident).await;
        pinger.timeout(timeout);

        let payload = [0u8; 32];
        let (_packet, rtt) = pinger
            .ping(PingSequence(seq), &payload)
            .await
            .map_err(|err| format!("icmp ping failed: {err}"))?;

        let rtt_ms = u32::try_from(rtt.as_millis()).unwrap_or(u32::MAX);
        Ok(rtt_ms)
    }
}

impl IcmpProber for SurgeIcmpProber {
    fn ping(&self, target_ip: IpAddr, timeout: Duration) -> Result<u32, String> {
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                tokio::task::block_in_place(|| handle.block_on(self.ping_async(target_ip, timeout)))
            }
            Err(_) => {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|err| format!("failed to create runtime for icmp probe: {err}"))?;
                rt.block_on(self.ping_async(target_ip, timeout))
            }
        }
    }
}

/// Injectable mock ICMP prober for rootless, deterministic unit and integration testing.
#[derive(Debug, Default)]
pub struct MockIcmpProber {
    scripted: Mutex<HashMap<IpAddr, VecDeque<Result<u32, String>>>>,
    defaults: Mutex<HashMap<IpAddr, Result<u32, String>>>,
}

impl MockIcmpProber {
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the fallback response returned for `ip` whenever its scripted queue is empty.
    pub fn set_default(&self, ip: IpAddr, response: Result<u32, String>) {
        if let Ok(mut defaults) = self.defaults.lock() {
            defaults.insert(ip, response);
        }
    }

    /// Enqueues an ordered sequence of probe outcomes for `ip`.
    pub fn push_responses<I>(&self, ip: IpAddr, responses: I)
    where
        I: IntoIterator<Item = Result<u32, String>>,
    {
        if let Ok(mut scripted) = self.scripted.lock() {
            let queue = scripted.entry(ip).or_default();
            queue.extend(responses);
        }
    }
}

impl IcmpProber for MockIcmpProber {
    fn ping(&self, target_ip: IpAddr, _timeout: Duration) -> Result<u32, String> {
        if let Ok(mut scripted) = self.scripted.lock() {
            if let Some(queue) = scripted.get_mut(&target_ip) {
                if let Some(next) = queue.pop_front() {
                    return next;
                }
            }
        }

        if let Ok(defaults) = self.defaults.lock() {
            if let Some(default_resp) = defaults.get(&target_ip) {
                return default_resp.clone();
            }
        }

        Err(format!("mock icmp timeout for {target_ip}"))
    }
}
