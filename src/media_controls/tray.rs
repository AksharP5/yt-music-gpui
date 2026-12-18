//! The notification area icon of a windowless player: a StatusNotifierItem whose menu,
//! over dbusmenu, can show the window or quit. The item lives on its own bus connection,
//! opened when the window closes into background playback and dropped when it opens, so
//! the host removes the icon with the connection. Without a tray host nothing shows, and
//! the player stays reachable as before.
//!
//! The few methods hosts call are answered by hand: zbus's interface macros cost more
//! binary size than the app's budget allows.

use super::Event;
use futures_lite::StreamExt;
use serde::Serialize;
use zbus::{
    MessageStream, blocking,
    message::{Header, Message, Type as MessageType},
    names::WellKnownName,
    zvariant::{ObjectPath, SerializeDict, Type, Value, as_value},
};

const ITEM: &str = "org.kde.StatusNotifierItem";
const MENU: &str = "com.canonical.dbusmenu";
const ITEM_PATH: &str = "/StatusNotifierItem";
const MENU_PATH: &str = "/MenuBar";
const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const ICON: &[u8] = include_bytes!("../../packaging/yt-music-gpui.svg");
/// GNOME's AppIndicator extension activates on click only if introspection lists Activate.
const ITEM_XML: &str = r#"<node><interface name="org.kde.StatusNotifierItem"><method name="Activate"><arg type="i" direction="in"/><arg type="i" direction="in"/></method></interface></node>"#;

const ROOT: i32 = 0;
const SHOW: i32 = 1;
const QUIT: i32 = 2;

/// The icon shows while this is alive.
pub(super) struct Tray {
    _serve: zbus::Task<()>,
    _connection: blocking::Connection,
}

impl Tray {
    pub(super) fn show(events: async_channel::Sender<Event>) -> zbus::Result<Self> {
        let name = WellKnownName::from_string_unchecked(format!(
            "org.kde.StatusNotifierItem-{}-1",
            std::process::id()
        ));
        let connection = blocking::connection::Builder::session()?
            .name(name.clone())?
            .build()?;
        let bus = connection.inner().clone();
        let serve = connection
            .inner()
            .executor()
            .spawn(serve(bus, name, events), "tray");
        Ok(Self {
            _serve: serve,
            _connection: connection,
        })
    }
}

async fn serve(
    bus: zbus::Connection,
    name: WellKnownName<'static>,
    events: async_channel::Sender<Event>,
) {
    let mut messages = MessageStream::from(&bus);
    // A host that starts later, or restarts, needs the item to register again.
    let rule = format!(
        "type='signal',sender='org.freedesktop.DBus',member='NameOwnerChanged',arg0='{WATCHER}'"
    );
    let _ = call(
        &bus,
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "AddMatch",
        &rule,
    )
    .await;
    register(&bus, &name).await;
    while let Some(Ok(message)) = messages.next().await {
        let header = message.header();
        match header.message_type() {
            MessageType::MethodCall => {
                let _ = answer(&bus, &message, &header, &events).await;
            }
            MessageType::Signal
                if header
                    .member()
                    .is_some_and(|member| member == "NameOwnerChanged") =>
            {
                let started = message
                    .body()
                    .deserialize::<(&str, &str, &str)>()
                    .is_ok_and(|(_, _, owner)| !owner.is_empty());
                if started {
                    register(&bus, &name).await;
                }
            }
            _ => {}
        }
    }
}

async fn call(
    bus: &zbus::Connection,
    destination: Option<&str>,
    path: &str,
    interface: &str,
    member: &str,
    argument: &str,
) -> zbus::Result<Message> {
    bus.call_method(destination, path, Some(interface), member, &(argument,))
        .await
}

async fn register(bus: &zbus::Connection, name: &WellKnownName<'_>) {
    // Fails when the desktop has no tray host, which leaves nothing to show.
    let _ = call(
        bus,
        Some(WATCHER),
        "/StatusNotifierWatcher",
        WATCHER,
        "RegisterStatusNotifierItem",
        name,
    )
    .await;
}

async fn answer(
    bus: &zbus::Connection,
    message: &Message,
    header: &Header<'_>,
    events: &async_channel::Sender<Event>,
) -> zbus::Result<()> {
    let path = header.path().map_or("", |path| path.as_str());
    let interface = header
        .interface()
        .map_or("", |interface| interface.as_str());
    let member = header.member().map_or("", |member| member.as_str());
    let body = message.body();
    match (path, interface, member) {
        (ITEM_PATH, ITEM, "Activate") => {
            send(events, Event::Raise);
            bus.reply(header, &()).await
        }
        (MENU_PATH, MENU, "GetLayout") => {
            let (id,): (i32,) = body.deserialize_unchecked()?;
            match layout(id) {
                Some(layout) => bus.reply(header, &(1_u32, layout)).await,
                None => invalid(bus, header).await,
            }
        }
        (MENU_PATH, MENU, "GetGroupProperties") => {
            let (ids,): (Vec<i32>,) = body.deserialize_unchecked()?;
            let properties: Vec<_> = ids
                .into_iter()
                .filter_map(|id| Some((id, &layout(id)?.properties)))
                .collect();
            bus.reply(header, &(properties,)).await
        }
        (MENU_PATH, MENU, "Event") => {
            let (id, event): (i32, &str) = body.deserialize_unchecked()?;
            if event == "clicked" {
                match id {
                    SHOW => send(events, Event::Raise),
                    QUIT => send(events, Event::Quit),
                    _ => {}
                }
            }
            bus.reply(header, &()).await
        }
        (MENU_PATH, MENU, "AboutToShow") => bus.reply(header, &(false,)).await,
        (ITEM_PATH, PROPERTIES, "Get") => {
            let (interface, name): (&str, &str) = body.deserialize()?;
            match (interface == ITEM || interface.is_empty())
                .then(|| item_property(name))
                .flatten()
            {
                Some(value) => bus.reply(header, &(value,)).await,
                None => unknown_property(bus, header, name).await,
            }
        }
        (MENU_PATH, PROPERTIES, "Get") => {
            let (interface, name): (&str, &str) = body.deserialize()?;
            match (interface == MENU || interface.is_empty())
                .then(|| menu_property(name))
                .flatten()
            {
                Some(value) => bus.reply(header, &(value,)).await,
                None => unknown_property(bus, header, name).await,
            }
        }
        (ITEM_PATH, PROPERTIES, "GetAll")
            if matches!(body.deserialize::<(&str,)>()?.0, ITEM | "") =>
        {
            bus.reply(
                header,
                &(ItemProperties {
                    icon_pixmap: icon_pixmaps(),
                    ..ITEM_PROPERTIES
                },),
            )
            .await
        }
        (MENU_PATH, PROPERTIES, "GetAll")
            if matches!(body.deserialize::<(&str,)>()?.0, MENU | "") =>
        {
            bus.reply(header, &(MENU_PROPERTIES,)).await
        }
        (ITEM_PATH, "org.freedesktop.DBus.Introspectable", "Introspect") => {
            bus.reply(header, &(ITEM_XML,)).await
        }
        _ => {
            bus.reply_error(
                header,
                "org.freedesktop.DBus.Error.UnknownMethod",
                &(member,),
            )
            .await
        }
    }
}

async fn invalid(bus: &zbus::Connection, header: &Header<'_>) -> zbus::Result<()> {
    bus.reply_error(
        header,
        "org.freedesktop.DBus.Error.InvalidArgs",
        &("No such menu item",),
    )
    .await
}

async fn unknown_property(
    bus: &zbus::Connection,
    header: &Header<'_>,
    name: &str,
) -> zbus::Result<()> {
    bus.reply_error(
        header,
        "org.freedesktop.DBus.Error.UnknownProperty",
        &(name,),
    )
    .await
}

fn icon_pixmaps() -> Vec<(i32, i32, Vec<u8>)> {
    [32, 64].into_iter().filter_map(pixmap).collect()
}

fn item_property(name: &str) -> Option<Value<'static>> {
    match name {
        "Category" => Some(ITEM_PROPERTIES.category.into()),
        "Id" => Some(ITEM_PROPERTIES.id.into()),
        "Title" => Some(ITEM_PROPERTIES.title.into()),
        "Status" => Some(ITEM_PROPERTIES.status.into()),
        "IconName" => Some(ITEM_PROPERTIES.icon_name.into()),
        "IconPixmap" => Some(icon_pixmaps().into()),
        "ItemIsMenu" => Some(ITEM_PROPERTIES.item_is_menu.into()),
        "Menu" => Some(ITEM_PROPERTIES.menu.clone().into()),
        _ => None,
    }
}

fn menu_property(name: &str) -> Option<Value<'static>> {
    match name {
        "Version" => Some(MENU_PROPERTIES.version.into()),
        "Status" => Some(MENU_PROPERTIES.status.into()),
        _ => None,
    }
}

fn send(events: &async_channel::Sender<Event>, event: Event) {
    let _ = events.try_send(event);
}

#[derive(SerializeDict, Type)]
#[zvariant(signature = "a{sv}", rename_all = "PascalCase")]
struct ItemProperties {
    category: &'static str,
    id: &'static str,
    title: &'static str,
    status: &'static str,
    icon_name: &'static str,
    icon_pixmap: Vec<(i32, i32, Vec<u8>)>,
    /// Xfce opens the menu on a left click unless this says otherwise.
    item_is_menu: bool,
    menu: ObjectPath<'static>,
}

const ITEM_PROPERTIES: ItemProperties = ItemProperties {
    category: "ApplicationStatus",
    id: "yt-music-gpui",
    title: "YouTube Music",
    status: "Active",
    icon_name: "yt-music-gpui",
    icon_pixmap: Vec::new(),
    item_is_menu: false,
    menu: ObjectPath::from_static_str_unchecked(MENU_PATH),
};

/// Version 3 added EventGroup and AboutToShowGroup, which hosts then call instead.
#[derive(SerializeDict, Type)]
#[zvariant(signature = "a{sv}", rename_all = "PascalCase")]
struct MenuProperties {
    version: u32,
    status: &'static str,
}

const MENU_PROPERTIES: MenuProperties = MenuProperties {
    version: 2,
    status: "normal",
};

/// The packaged icon as ARGB pixels, for hosts that cannot find it in the icon theme.
fn pixmap(size: u32) -> Option<(i32, i32, Vec<u8>)> {
    use resvg::{tiny_skia, usvg};
    let tree = usvg::Tree::from_data(ICON, &usvg::Options::default()).ok()?;
    let mut pixmap = tiny_skia::Pixmap::new(size, size)?;
    let scale = size as f32 / tree.size().width();
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    let argb = pixmap
        .pixels()
        .iter()
        .flat_map(|pixel| {
            let color = pixel.demultiply();
            [color.alpha(), color.red(), color.green(), color.blue()]
        })
        .collect();
    let size = i32::try_from(size).ok()?;
    Some((size, size, argb))
}

#[derive(SerializeDict, Type)]
#[zvariant(signature = "a{sv}")]
struct Properties {
    label: Option<&'static str>,
    #[zvariant(rename = "children-display")]
    children_display: Option<&'static str>,
}

/// A menu item and, nested as variants, its children.
#[derive(Serialize, Type)]
struct Layout {
    id: i32,
    properties: Properties,
    children: &'static [as_value::Serialize<'static, Layout>],
}

const fn item(id: i32, label: &'static str) -> Layout {
    Layout {
        id,
        properties: Properties {
            label: Some(label),
            children_display: None,
        },
        children: &[],
    }
}

static SHOW_ITEM: Layout = item(SHOW, "Show");
static QUIT_ITEM: Layout = item(QUIT, "Quit");
static ROOT_ITEM: Layout = Layout {
    id: ROOT,
    properties: Properties {
        label: None,
        children_display: Some("submenu"),
    },
    children: &[
        as_value::Serialize(&SHOW_ITEM),
        as_value::Serialize(&QUIT_ITEM),
    ],
};

fn layout(id: i32) -> Option<&'static Layout> {
    match id {
        ROOT => Some(&ROOT_ITEM),
        SHOW => Some(&SHOW_ITEM),
        QUIT => Some(&QUIT_ITEM),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use zbus::zvariant::{Endian, OwnedValue, serialized::Context};

    fn round_trip_dict<T: Serialize + Type>(value: &T) -> HashMap<String, OwnedValue> {
        let context = Context::new_dbus(Endian::Little, 0);
        let bytes = zbus::zvariant::to_bytes(context, value).unwrap();
        let (dict, _): (HashMap<String, OwnedValue>, _) = bytes.deserialize().unwrap();
        dict
    }

    #[test]
    fn properties_get_matches_every_item_and_menu_property() {
        let all_item = round_trip_dict(&ItemProperties {
            icon_pixmap: icon_pixmaps(),
            ..ITEM_PROPERTIES
        });
        assert!(!all_item.is_empty());
        for (name, expected) in &all_item {
            let got = OwnedValue::try_from(
                item_property(name).unwrap_or_else(|| panic!("missing item property {name}")),
            )
            .unwrap();
            assert_eq!(&got, expected, "item property {name} diverged from GetAll");
        }
        assert!(item_property("UnknownProperty").is_none());

        let all_menu = round_trip_dict(&MENU_PROPERTIES);
        assert!(!all_menu.is_empty());
        for (name, expected) in &all_menu {
            let got = OwnedValue::try_from(
                menu_property(name).unwrap_or_else(|| panic!("missing menu property {name}")),
            )
            .unwrap();
            assert_eq!(&got, expected, "menu property {name} diverged from GetAll");
        }
        assert!(menu_property("UnknownProperty").is_none());
    }
}
