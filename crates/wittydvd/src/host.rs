// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! What the module asks of the server. Reading an item is as the person asking, so what they may not see is
//! refused by the host; the store is the module's own.

use serde_json::Value;
use std::{collections::BTreeMap, future::Future};
use witty::{
    Cx, Problem,
    host::{Item, ListStoreParams, PutStoreParams, SettingsPut, StorePut},
};

/// Who is asking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Who {
    /// Their account.
    pub id: String,
    /// Whether they administer the server.
    pub admin: bool,
}

/// The server, as far as the module's own routes need it.
pub trait Server: Send + Sync {
    /// Who is asking, if anyone.
    fn who(&self) -> Option<Who>;
    /// An item, as the person asking: a 404 for one they may not see or that doesn't exist.
    fn item(&self, id: &str) -> impl Future<Output = Result<Item, Problem>> + Send;
    /// What the module keeps under a key.
    fn stored(&self, key: &str) -> impl Future<Output = Result<Option<Value>, Problem>> + Send;
    /// Keeps something under a key.
    fn store(&self, key: &str, value: Value) -> impl Future<Output = Result<(), Problem>> + Send;
    /// Forgets a key (nothing happens when it isn't there).
    fn forget(&self, key: &str) -> impl Future<Output = Result<(), Problem>> + Send;
    /// Every key that begins with a prefix.
    fn keys(&self, prefix: &str) -> impl Future<Output = Result<Vec<String>, Problem>> + Send;
    /// Sets the route an item plays with (setPlayRoute, capability `library.write`).
    fn set_play_route(&self, item: &str, route: &str) -> impl Future<Output = Result<(), Problem>> + Send;
    /// The module's settings (getSettings): what an administrator set; a missing one is its default.
    fn settings(&self) -> impl Future<Output = Result<BTreeMap<String, Value>, Problem>> + Send;
    /// Changes some of the module's settings and keeps the rest (putSettings). The host refuses a person who
    /// isn't an administrator and tells the module with `settings.changed`.
    fn save_settings(&self, values: BTreeMap<String, Value>) -> impl Future<Output = Result<(), Problem>> + Send;
}

/// The server, from inside a route or an event.
pub struct CxServer<'a>(pub &'a Cx);

impl Server for CxServer<'_> {
    fn who(&self) -> Option<Who> {
        self.0.person().map(|p| Who { id: p.id.clone(), admin: p.admin })
    }

    async fn item(&self, id: &str) -> Result<Item, Problem> {
        self.0.host().get_item(id, &witty::host::GetItemParams::default()).await
    }

    async fn stored(&self, key: &str) -> Result<Option<Value>, Problem> {
        match self.0.host_as_module().get_store(key).await {
            Ok(v) => Ok(Some(v.value)),
            Err(p) if p.status == 404 => Ok(None),
            Err(p) => Err(p),
        }
    }

    async fn store(&self, key: &str, value: Value) -> Result<(), Problem> {
        self.0.host_as_module().put_store(key, &PutStoreParams::default(), &StorePut { value }).await.map(drop)
    }

    async fn forget(&self, key: &str) -> Result<(), Problem> {
        match self.0.host_as_module().delete_store(key).await {
            Err(p) if p.status != 404 => Err(p),
            _ => Ok(()),
        }
    }

    async fn set_play_route(&self, item: &str, route: &str) -> Result<(), Problem> {
        self.0.host_as_module().set_play_route(item, &witty::host::PlayRoute { route: route.into() }).await
    }

    async fn settings(&self) -> Result<BTreeMap<String, Value>, Problem> {
        Ok(self.0.host().get_settings().await?.values)
    }

    async fn save_settings(&self, values: BTreeMap<String, Value>) -> Result<(), Problem> {
        self.0.host().put_settings(&SettingsPut { values }).await
    }

    async fn keys(&self, prefix: &str) -> Result<Vec<String>, Problem> {
        let mut out = vec![];
        let mut cursor = None;
        loop {
            let page = self.0.host_as_module().list_store(&ListStoreParams { prefix: Some(prefix.into()), cursor }).await?;
            out.extend(page.entries.into_iter().map(|e| e.key));
            match page.next {
                Some(c) => cursor = Some(c),
                None => return Ok(out),
            }
        }
    }
}
