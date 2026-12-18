use super::{
    super::{client, Endpoints, Link, STARTING},
    grant::{Grant, Permit},
    Current, Gateway, Links, Router, STALE,
};
use anyhow::{ensure, Context, Result};
use std::{sync::Arc, time::Instant};
use tokio::sync::{watch, Mutex};
use zeroize::Zeroizing;

pub(super) async fn prepare(
    gateway: &Gateway,
    grant: Grant,
    router: Router,
    expires: Instant,
) -> Result<Link> {
    let owner = gateway.clone();
    gateway
        .run(move |s| {
            let name = grant.name.clone();
            ensure!(Instant::now() < expires, STALE);
            grant.recheck(s)?;
            let credential = s
                .credentials
                .as_ref()
                .context(STALE)?
                .open_live(&name, &grant.credentials)?;
            ensure!(
                (1..=4096).contains(&credential.len())
                    && credential
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-._:".contains(&b)),
                STALE
            );
            let mut proof = Zeroizing::new([0u8; 32]);
            getrandom::fill(&mut *proof).map_err(|_| anyhow::anyhow!(STALE))?;
            #[cfg(test)]
            let endpoints = Endpoints::Offline;
            #[cfg(not(test))]
            let endpoints = Endpoints::Provider;
            let client = client(endpoints)?;
            ensure!(Instant::now() < expires, STALE);
            let transport = owner.bind_locked(s, &name, &*proof, None, Some(Permit::new(grant)))?;
            let link = Link {
                transport,
                proof,
                credential,
                router,
                client,
                endpoints,
            };
            link.health().set(STARTING);
            Ok(link)
        })
        .await
}

pub(super) fn start(link: Link, id: String, bot: String) -> Current {
    let slots = link.transport.gateway.slots.clone();
    let binding = Arc::downgrade(&link.transport.binding);
    let (stop, rx) = watch::channel(false);
    let task = tokio::spawn(link.run(rx, None));
    let links = Links {
        stop,
        tasks: Mutex::new(vec![task]),
        slots,
        authority: Mutex::new(None),
    };
    Current {
        id,
        bot,
        binding,
        links,
    }
}
