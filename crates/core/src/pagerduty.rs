//! PagerDuty, through its own MCP server. The user signs in in the browser; the company
//! registers Notifier once and hands out the client ID.

use crate::mcp::{Client, SignedOut};
use crate::signin::{self, Service};
use crate::store::Store;
use crate::tools::Access;
use crate::{secret, web};
use anyhow::{Context, Result, ensure};
use std::time::Duration;

const NAME: &str = "pagerduty";
pub const REGIONS: [(&str, &str, &str); 2] = [("us", "US", "https://mcp.pagerduty.com/mcp"), ("eu", "EU", "https://mcp.eu.pagerduty.com/mcp")];
/// To fill in when registering. PagerDuty lets the app listen on any other port as well.
pub const REDIRECT: &str = "http://127.0.0.1:8765/callback";
pub const SCOPES: &str = "incidents.read incidents.write oncalls.read users.read services.read escalation_policies.read";

pub const STEPS: &str = "Your company registers Notifier once; that takes a PagerDuty manager or admin:\n\
1. In PagerDuty, open Integrations > App Registration and add an app named Notifier.\n\
2. Choose Scoped OAuth and clear “Confidential client”.\n\
3. Fill in the address and permissions below.\n\
Everyone then pastes the client ID here and connects.";

/// Place in [`REGIONS`].
pub fn region(store: &Store) -> Result<usize> {
    let set = store.state("pagerduty_region")?;
    Ok(REGIONS.iter().position(|r| set.as_deref() == Some(r.0)).unwrap_or(0))
}

fn service(store: &Store) -> Result<Option<Service>> {
    let Some(client) = store.state("pagerduty_client")?.filter(|c| !c.is_empty()) else { return Ok(None) };
    Ok(Some(Service {
        name: NAME,
        label: "PagerDuty",
        authorize: "https://identity.pagerduty.com/oauth/authorize".into(),
        token: "https://identity.pagerduty.com/oauth/token".into(),
        client,
        scope: SCOPES.into(),
        resource: REGIONS[region(store)?].2.into(),
    }))
}

/// What is missing on this computer, if anything.
pub fn missing() -> Option<String> {
    if !web::ready() {
        return Some("PagerDuty needs the program “curl”, which was not found on this computer.".into());
    }
    secret::ready().err().map(|e| format!("The sign-in cannot be kept safely: {e:#}"))
}

/// Sign in through the browser. Returns when the user is back.
pub fn connect(store: &Store, client: &str) -> Result<()> {
    let client = signin::client_id(client)?;
    if let Some(m) = missing() {
        anyhow::bail!(m);
    }
    store.set_state("pagerduty_client", client)?;
    let service = service(store)?.context("no client ID")?;
    service.connect(crate::open_url, Duration::from_secs(300))?;
    let tools = session(store)?.context("PagerDuty did not keep the sign-in")?.tools()?;
    ensure!(!tools.is_empty(), "PagerDuty offers nothing to this account");
    store.set_state("pagerduty_tools", &serde_json::to_string(&tools)?)
}

pub fn disconnect(store: &Store) -> Result<()> {
    if let Some(s) = service(store)? {
        s.disconnect()?;
    }
    store.set_state("pagerduty_tools", "")
}

/// None when the user has to sign in.
pub fn session(store: &Store) -> Result<Option<Client>> {
    let Some(service) = service(store)? else { return Ok(None) };
    let Some(token) = service.access()? else { return Ok(None) };
    match Client::connect(&service.resource, &token) {
        Err(e) if e.is::<SignedOut>() => Ok(None),
        other => other.map(Some),
    }
}

/// Someone who never connected does not use it, so nothing is asked of them.
pub fn check() -> (Access, String) {
    let state = || -> Result<Access> {
        let store = Store::open_default()?;
        if store.state("pagerduty_tools")?.is_none_or(|t| t.is_empty()) {
            return Ok(Access::Missing);
        }
        Ok(if session(&store)?.is_some() { Access::Ok } else { Access::SignedOut })
    };
    state().map_or_else(|e| (Access::Unknown, format!("{e:#}")), |a| (a, String::new()))
}
