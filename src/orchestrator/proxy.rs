use std::{collections::HashMap, net::Ipv4Addr, time::SystemTime};

use tokio::sync::watch;

use crate::orchestrator::SandboxState;
use crate::types::SandboxId;

#[derive(Clone, Debug)]
pub struct ProxyTarget {
    pub ip: Ipv4Addr,
    generation: Option<watch::Sender<bool>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProxyLookupResult {
    Ready(ProxyTarget),
    NotFound,
    Paused { auto_resume: bool },
    Unavailable(SandboxState),
    Unsupported,
    RouteMissing,
}

#[derive(Clone, Debug)]
pub(crate) struct ProxyRoute {
    target: Option<ProxyTarget>,
    version: u64,
    updated_at: SystemTime,
}

#[derive(Debug, Default)]
pub(crate) struct ProxyRouteTable {
    routes: HashMap<SandboxId, ProxyRoute>,
}

impl ProxyTarget {
    pub fn new(host_interaction_ip: Ipv4Addr) -> Self {
        Self {
            ip: host_interaction_ip,
            generation: None,
        }
    }
    pub(crate) async fn invalidated(&self) {
        if let Some(generation) = &self.generation {
            let mut receiver = generation.subscribe();
            let _ = receiver.wait_for(|invalidated| *invalidated).await;
        } else {
            std::future::pending::<()>().await;
        }
    }
}

impl PartialEq for ProxyTarget {
    fn eq(&self, other: &Self) -> bool {
        self.ip == other.ip
    }
}

impl Eq for ProxyTarget {}

impl ProxyRoute {
    pub fn new(mut target: Option<ProxyTarget>, version: u64) -> Self {
        if let Some(target) = &mut target {
            let (generation, _) = watch::channel(false);
            target.generation = Some(generation);
        }
        Self {
            target,
            version,
            updated_at: SystemTime::now(),
        }
    }

    fn invalidate(&self) {
        if let Some(generation) = self
            .target
            .as_ref()
            .and_then(|target| target.generation.as_ref())
        {
            generation.send_replace(true);
        }
    }

    /// An entry without a target belongs to a provider that opts out of proxying.
    pub fn target(&self) -> Option<&ProxyTarget> {
        self.target.as_ref()
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    pub fn updated_at(&self) -> SystemTime {
        self.updated_at
    }
}

impl ProxyRouteTable {
    pub fn upsert(
        &mut self,
        sandbox_id: SandboxId,
        target: Option<ProxyTarget>,
        version: u64,
    ) -> ProxyRoute {
        let route = ProxyRoute::new(target, version);
        if let Some(previous) = self.routes.insert(sandbox_id, route.clone()) {
            previous.invalidate();
        }
        route
    }

    pub fn remove(&mut self, sandbox_id: &SandboxId) -> Option<ProxyRoute> {
        let route = self.routes.remove(sandbox_id)?;
        route.invalidate();
        Some(route)
    }

    #[cfg(test)]
    pub fn proxy_target(&self, sandbox_id: &SandboxId) -> Option<ProxyTarget> {
        self.routes
            .get(sandbox_id)
            .and_then(|route| route.target().cloned())
    }

    pub fn route(&self, sandbox_id: &SandboxId) -> Option<&ProxyRoute> {
        self.routes.get(sandbox_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn replacing_route_revokes_old_target_even_when_ip_is_reused() {
        let id = SandboxId::new();
        let mut table = ProxyRouteTable::default();
        let target = ProxyTarget::new(Ipv4Addr::LOCALHOST);
        let old = table
            .upsert(id, Some(target.clone()), 1)
            .target()
            .unwrap()
            .clone();
        let new = table.upsert(id, Some(target), 2).target().unwrap().clone();
        old.invalidated().await;
        assert!(!*new.generation.as_ref().unwrap().borrow());
        table.remove(&id);
        new.invalidated().await;
    }

    #[test]
    fn proxy_table_only_exposes_inserted_routes() {
        let sandbox_id = SandboxId::new();
        let target = ProxyTarget::new(Ipv4Addr::LOCALHOST);
        let mut table = ProxyRouteTable::default();

        table.upsert(sandbox_id, Some(target.clone()), 1);
        assert_eq!(table.proxy_target(&sandbox_id), Some(target.clone()));

        table.upsert(sandbox_id, Some(target.clone()), 2);
        assert_eq!(table.proxy_target(&sandbox_id), Some(target));
        assert_eq!(table.routes.get(&sandbox_id).unwrap().version(), 2);
    }

    #[test]
    fn proxy_table_remove_drops_route() {
        let sandbox_id = SandboxId::new();
        let mut table = ProxyRouteTable::default();

        table.upsert(sandbox_id, Some(ProxyTarget::new(Ipv4Addr::LOCALHOST)), 3);
        let _removed = table.remove(&sandbox_id).unwrap();

        assert!(!table.routes.contains_key(&sandbox_id));
        assert!(table.proxy_target(&sandbox_id).is_none());
    }
}
