// SPDX-License-Identifier: GPL-3.0-only

//! Whether the pull-down shade of a tablet is on screen. It owns a name on the session bus for as
//! long as it is, so nothing is left behind if it crashes.

use cosmic::iced::{Subscription, stream};
use futures::channel::mpsc::Sender;
use futures::{SinkExt, StreamExt};
use zbus::Connection;
use zbus::fdo::DBusProxy;

const NAME: &str = "io.github.cosmic_ext.TabletShade.Open";

struct Watch(Connection);

impl std::hash::Hash for Watch {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        NAME.hash(state);
    }
}

pub fn subscription(connection: Connection) -> Subscription<bool> {
    Subscription::run_with(Watch(connection), |Watch(connection)| {
        let connection = connection.clone();
        stream::channel(4, move |mut output: Sender<bool>| async move {
            if let Err(err) = watch(&connection, &mut output).await {
                log::error!("cannot watch {NAME}: {err}");
            }
            std::future::pending::<()>().await;
        })
    })
}

async fn watch(connection: &Connection, output: &mut Sender<bool>) -> zbus::Result<()> {
    let bus = DBusProxy::new(connection).await?;
    let mut changes = bus
        .receive_name_owner_changed_with_args(&[(0, NAME)])
        .await?;
    // After subscribing, so no change is missed.
    _ = output
        .send(bus.name_has_owner(NAME.try_into()?).await?)
        .await;
    while let Some(change) = changes.next().await {
        _ = output.send(change.args()?.new_owner().is_some()).await;
    }
    Ok(())
}
