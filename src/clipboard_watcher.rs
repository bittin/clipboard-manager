#![allow(dead_code)]
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{self, PipeReader, Write},
    os::fd::AsFd,
    sync::Arc,
};

use cosmic::cctk::{
    sctk::reexports::protocols_wlr::data_control::v1::client::{
        zwlr_data_control_device_v1::{self, ZwlrDataControlDeviceV1},
        zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
        zwlr_data_control_offer_v1::{self, ZwlrDataControlOfferV1},
        zwlr_data_control_source_v1::{self, ZwlrDataControlSourceV1},
    },
    wayland_client::{
        self, ConnectError, Connection, Dispatch, DispatchError, EventQueue, Proxy, QueueHandle,
        delegate_dispatch, event_created_child,
        globals::{BindError, GlobalError, GlobalListContents, registry_queue_init},
        protocol::{
            wl_registry::WlRegistry,
            wl_seat::{self, WlSeat},
        },
    },
};

use crate::db::MimeDataMap;

const BLOCKED_ATOMS: &[&str] = &[
    "SAVE_TARGETS",
    "TARGETS",
    "MULTIPLE",
    "TIMESTAMP",
    "COMPOUND_TEXT",
];

/// Offered by password managers with content that should not be kept.
const SECRET_HINT: &str = "x-kde-passwordManagerHint";

/// Seat to operate on.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Hash, PartialOrd, Ord, Default)]
pub enum Seat<'a> {
    /// Operate on one of the existing seats depending on the order returned by the compositor.
    ///
    /// This is perfectly fine when only a single seat is present, so for most configurations.
    #[default]
    Unspecified,
    /// Operate on a seat with the given name.
    Specific(&'a str),
}

#[derive(Default)]
pub struct SeatData {
    /// The name of this seat, if any.
    pub name: Option<String>,

    /// The data device of this seat, if any.
    pub device: Option<ZwlrDataControlDeviceV1>,

    /// The data offer of this seat, if any.
    pub offer: Option<ZwlrDataControlOfferV1>,

    /// The primary-selection data offer of this seat, if any.
    pub primary_offer: Option<ZwlrDataControlOfferV1>,
}

impl SeatData {
    /// Sets this seat's name.
    pub fn set_name(&mut self, name: String) {
        self.name = Some(name)
    }

    /// Sets this seat's device.
    ///
    /// Destroys the old one, if any.
    pub fn set_device(&mut self, device: Option<ZwlrDataControlDeviceV1>) {
        let old_device = self.device.take();
        self.device = device;

        if let Some(device) = old_device {
            device.destroy();
        }
    }

    /// Sets this seat's data offer.
    ///
    /// Returns and destroys the old one, if any. The caller is responsible for
    /// removing the old offer from any state maps (e.g., offers HashMap).
    pub fn set_offer(
        &mut self,
        new_offer: Option<ZwlrDataControlOfferV1>,
    ) -> Option<ZwlrDataControlOfferV1> {
        let old_offer = self.offer.take();
        self.offer = new_offer;

        if let Some(ref offer) = old_offer {
            offer.destroy();
        }
        old_offer
    }

    /// Sets this seat's primary-selection data offer.
    ///
    /// Returns and destroys the old one, if any. The caller is responsible for
    /// removing the old offer from any state maps (e.g., offers HashMap).
    pub fn set_primary_offer(
        &mut self,
        new_offer: Option<ZwlrDataControlOfferV1>,
    ) -> Option<ZwlrDataControlOfferV1> {
        let old_offer = self.primary_offer.take();
        self.primary_offer = new_offer;

        if let Some(ref offer) = old_offer {
            offer.destroy();
        }
        old_offer
    }
}

pub struct CommonState {
    pub connection: Connection,
    pub seats: Vec<(WlSeat, SeatData)>,
    pub clipboard_manager: ZwlrDataControlManagerV1,
}

impl CommonState {
    fn get_mut_seat(&mut self, seat: &WlSeat) -> Option<&mut SeatData> {
        self.seats
            .iter_mut()
            .find(|e| &e.0 == seat)
            .map(|e| &mut e.1)
    }
}

impl<S> Dispatch<WlSeat, (), S> for CommonState
where
    S: Dispatch<WlSeat, ()> + AsMut<CommonState>,
{
    fn event(
        parent: &mut S,
        seat: &WlSeat,
        event: <WlSeat as wayland_client::Proxy>::Event,
        _data: &(),
        _conn: &wayland_client::Connection,
        _qh: &wayland_client::QueueHandle<S>,
    ) {
        let state = parent.as_mut();

        if let wl_seat::Event::Name { name } = event {
            if let Some(seat_data) = state.get_mut_seat(seat) {
                seat_data.set_name(name);
            } else {
                warn!("received name event for unknown seat");
            }
        }
    }
}

/// What one selection offers. Each kind of content is asked for with
/// [`Selection::receive`].
pub struct Selection {
    offer: Option<ZwlrDataControlOfferV1>,
    connection: Connection,
    pub mime_types: Vec<String>,
}

impl Selection {
    pub fn receive(&self, mime_type: &str) -> Result<PipeReader, Error> {
        let (read, write) = std::io::pipe().map_err(Error::PipeCreation)?;

        if let Some(offer) = &self.offer {
            offer.receive(mime_type.to_string(), write.as_fd());
        }
        drop(write);

        // Flush so the compositor can prompt the source app to write.
        self.connection.flush().map_err(Error::WaylandFlush)?;

        Ok(read)
    }
}

/// Puts content on the clipboard through the data control protocol. The normal
/// way needs the keyboard focus, which the applet only has while its popup is open.
#[derive(Clone, Debug)]
pub struct Provider {
    connection: Connection,
    manager: ZwlrDataControlManagerV1,
    device: ZwlrDataControlDeviceV1,
    queue: QueueHandle<State>,
}

impl Provider {
    pub fn provide(&self, data: MimeDataMap) -> Result<(), Error> {
        let mime_types: Vec<String> = data.keys().cloned().collect();
        let source = self.manager.create_data_source(&self.queue, Arc::new(data));

        for mime_type in mime_types {
            source.offer(mime_type);
        }
        self.device.set_selection(Some(&source));

        self.connection.flush().map_err(Error::WaylandFlush)
    }
}

struct State {
    common: CommonState,
    // The value is the set of MIME types in the offer.
    // Offers are cleaned up when replaced (in Selection/PrimarySelection events) or consumed (in start_watching).
    offers: HashMap<ZwlrDataControlOfferV1, HashSet<String>>,
    got_primary_selection: bool,
    /// Set by a Selection event, taken by `start_watching`.
    new_selection: bool,
    // waker: Waker,
}

delegate_dispatch!(State: [WlSeat: ()] => CommonState);

impl AsMut<CommonState> for State {
    fn as_mut(&mut self) -> &mut CommonState {
        &mut self.common
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _state: &mut Self,
        _proxy: &WlRegistry,
        _event: <WlRegistry as wayland_client::Proxy>::Event,
        _data: &GlobalListContents,
        _conn: &wayland_client::Connection,
        _qhandle: &wayland_client::QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwlrDataControlManagerV1, ()> for State {
    fn event(
        _state: &mut Self,
        _proxy: &ZwlrDataControlManagerV1,
        _event: <ZwlrDataControlManagerV1 as wayland_client::Proxy>::Event,
        _data: &(),
        _conn: &wayland_client::Connection,
        _qhandle: &wayland_client::QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwlrDataControlDeviceV1, WlSeat> for State {
    fn event(
        state: &mut Self,
        _device: &ZwlrDataControlDeviceV1,
        event: <ZwlrDataControlDeviceV1 as wayland_client::Proxy>::Event,
        seat: &WlSeat,
        _conn: &wayland_client::Connection,
        _qh: &wayland_client::QueueHandle<Self>,
    ) {
        match event {
            zwlr_data_control_device_v1::Event::DataOffer { id } => {
                state.offers.insert(id, HashSet::new());
            }
            zwlr_data_control_device_v1::Event::Selection { id } => {
                state.new_selection = true;
                if let Some(seat_data) = state.common.get_mut_seat(seat) {
                    // Remove the old offer from the offers map before replacing
                    if let Some(old_offer) = seat_data.set_offer(id) {
                        state.offers.remove(&old_offer);
                    }
                } else {
                    warn!("received selection event for unknown seat");
                }
            }
            zwlr_data_control_device_v1::Event::Finished => {
                // Destroy the device stored in the seat as it's no longer valid.
                if let Some(seat_data) = state.common.get_mut_seat(seat) {
                    seat_data.set_device(None);
                } else {
                    warn!("received finished event for unknown seat");
                }
            }
            zwlr_data_control_device_v1::Event::PrimarySelection { id } => {
                state.got_primary_selection = true;
                if let Some(seat_data) = state.common.get_mut_seat(seat) {
                    // Remove the old offer from the offers map before replacing
                    if let Some(old_offer) = seat_data.set_primary_offer(id) {
                        state.offers.remove(&old_offer);
                    }
                } else {
                    warn!("received primary selection event for unknown seat");
                }
            }
            _ => (),
        }
    }

    event_created_child!(State, ZwlrDataControlDeviceV1, [
        zwlr_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ZwlrDataControlOfferV1, ()),
    ]);
}

impl Dispatch<ZwlrDataControlOfferV1, ()> for State {
    fn event(
        state: &mut Self,
        offer: &ZwlrDataControlOfferV1,
        event: <ZwlrDataControlOfferV1 as wayland_client::Proxy>::Event,
        _data: &(),
        _conn: &wayland_client::Connection,
        _qhandle: &wayland_client::QueueHandle<Self>,
    ) {
        if let zwlr_data_control_offer_v1::Event::Offer { mime_type } = event {
            if let Some(offer_mimes) = state.offers.get_mut(offer) {
                offer_mimes.insert(mime_type);
            } else {
                warn!("received offer event for unknown offer id");
            }
        }
    }
}

impl Dispatch<ZwlrDataControlSourceV1, Arc<MimeDataMap>> for State {
    fn event(
        _state: &mut Self,
        source: &ZwlrDataControlSourceV1,
        event: <ZwlrDataControlSourceV1 as wayland_client::Proxy>::Event,
        data: &Arc<MimeDataMap>,
        _conn: &wayland_client::Connection,
        _qhandle: &wayland_client::QueueHandle<Self>,
    ) {
        match event {
            zwlr_data_control_source_v1::Event::Send { mime_type, fd } => {
                let data = data.clone();
                // A slow reader must not hold up the watcher.
                std::thread::spawn(move || {
                    if let Some(content) = data.get(&mime_type)
                        && let Err(e) = File::from(fd).write_all(content)
                    {
                        debug!("can't write {mime_type}: {e}");
                    }
                });
            }
            zwlr_data_control_source_v1::Event::Cancelled => source.destroy(),
            _ => (),
        }
    }
}

#[derive(thiserror::Error, Debug)]
pub enum Error {
    #[error("Couldn't connect to the Wayland compositor")]
    WaylandConnection(#[source] ConnectError),

    #[error("Wayland compositor communication error")]
    WaylandCommunication(#[source] DispatchError),

    #[error("Wayland connection flush error")]
    WaylandFlush(#[source] wayland_client::backend::WaylandError),

    #[error("Wayland registry error: invalid object id")]
    RegistryInvalidId,

    #[error(
        "A required Wayland protocol ({} version {}) is not supported by the compositor",
        name,
        version
    )]
    MissingProtocol { name: &'static str, version: u32 },

    #[error("There are no seats")]
    NoSeats,

    #[error("The clipboard of the requested seat is empty")]
    ClipboardEmpty,

    #[error("The compositor does not support primary selection")]
    PrimarySelectionUnsupported,

    #[error("The requested seat was not found")]
    SeatNotFound,

    #[error("Couldn't create a pipe for content transfer")]
    PipeCreation(#[source] io::Error),

    #[error("Offer not found in state")]
    OfferNotFound,
}

pub struct Watcher {
    state: State,
    queue: EventQueue<State>,
    primary: bool,
}

pub fn initialize<S>() -> Result<(EventQueue<S>, CommonState), Error>
where
    S: Dispatch<WlRegistry, GlobalListContents> + 'static,
    S: Dispatch<ZwlrDataControlManagerV1, ()>,
    S: Dispatch<WlSeat, ()>,
    S: AsMut<CommonState>,
{
    // Connect to the Wayland compositor.
    let conn = Connection::connect_to_env().map_err(Error::WaylandConnection)?;

    // Retrieve the global interfaces.
    let (globals, queue) = registry_queue_init::<S>(&conn).map_err(|err| match err {
        GlobalError::Backend(err) => Error::WaylandCommunication(err.into()),
        GlobalError::InvalidId(_) => {
            warn!("Wayland registry returned invalid id");
            Error::RegistryInvalidId
        }
    })?;
    let qh = &queue.handle();

    // Verify that we got the clipboard manager.
    let clipboard_manager = match globals.bind(qh, 1..=1, ()) {
        Ok(manager) => manager,
        Err(BindError::NotPresent | BindError::UnsupportedVersion) => {
            return Err(Error::MissingProtocol {
                name: ZwlrDataControlManagerV1::interface().name,
                version: 1,
            });
        }
    };

    let registry = globals.registry();
    let seats = globals.contents().with_list(|globals| {
        globals
            .iter()
            .filter(|global| global.interface == WlSeat::interface().name && global.version >= 2)
            .map(|global| {
                let seat = registry.bind(global.name, 2, qh, ());
                (seat, SeatData::default())
            })
            .collect()
    });

    let state = CommonState {
        connection: conn,
        seats,
        clipboard_manager,
    };

    Ok((queue, state))
}

impl Watcher {
    pub fn init() -> Result<Self, Error> {
        let (queue, mut common) = initialize::<State>()?;

        // Check if there are no seats.
        if common.seats.is_empty() {
            return Err(Error::NoSeats);
        }

        // Go through the seats and get their data devices.
        for (seat, data) in &mut common.seats {
            let device =
                common
                    .clipboard_manager
                    .get_data_device(seat, &queue.handle(), seat.clone());
            data.set_device(Some(device));
        }

        let state = State {
            common,
            offers: HashMap::new(),
            got_primary_selection: false,
            new_selection: false,
        };

        Ok(Watcher {
            state,
            queue,
            primary: false,
        })
    }

    /// `None` when the seat has no data device anymore.
    pub fn provider(&self) -> Option<Provider> {
        let (_, seat) = self.state.common.seats.first()?;

        Some(Provider {
            connection: self.state.common.connection.clone(),
            manager: self.state.common.clipboard_manager.clone(),
            device: seat.device.clone()?,
            queue: self.queue.handle(),
        })
    }

    // note: returning an iter cause some bugs with pipes
    pub fn start_watching(&mut self, seat: Seat<'_>) -> Result<Selection, Error> {
        // Seat, output and other events wake the queue too. Without a new
        // selection there is nothing to report, and the offer is already used.
        loop {
            self.queue
                .blocking_dispatch(&mut self.state)
                .map_err(Error::WaylandCommunication)?;

            if std::mem::take(&mut self.state.new_selection) || self.primary {
                break;
            }
        }

        // Check if the compositor supports primary selection.
        if self.primary && !self.state.got_primary_selection {
            return Err(Error::PrimarySelectionUnsupported);
        }

        // Figure out which offer we're interested in.
        let data = match seat {
            Seat::Unspecified => self.state.common.seats.first().map(|e| &e.1),
            Seat::Specific(name) => self
                .state
                .common
                .seats
                .iter()
                .find(|data| data.1.name.as_deref() == Some(name))
                .map(|e| &e.1),
        };

        let Some(data) = data else {
            return Err(Error::SeatNotFound);
        };

        let offer = if self.primary {
            &data.primary_offer
        } else {
            &data.offer
        };

        // Check if we found anything.
        match offer.clone() {
            Some(offer) => {
                // Note: In rare cases the offer may not be in the map if Selection events
                // arrived in an unexpected order. Use empty set as fallback to avoid breaking
                // the watcher loop entirely.
                let mime_types = self.state.offers.remove(&offer).unwrap_or_else(|| {
                    warn!("offer not found in state map, using empty set");
                    HashSet::new()
                });

                // If no mime types, treat as empty clipboard
                if mime_types.is_empty() {
                    return Err(Error::ClipboardEmpty);
                }

                // Secrets are not even read, so they never reach the history.
                if mime_types.contains(SECRET_HINT) {
                    info!("skipping an entry marked as secret");
                    return Ok(Selection {
                        offer: None,
                        connection: self.state.common.connection.clone(),
                        mime_types: Vec::new(),
                    });
                }

                let mime_types = mime_types
                    .into_iter()
                    .filter(|mime_type| {
                        let blocked = BLOCKED_ATOMS.contains(&mime_type.as_str());
                        if blocked {
                            debug!("skipping X11 atom: {mime_type}");
                        }
                        !blocked
                    })
                    .collect();

                Ok(Selection {
                    offer: Some(offer),
                    connection: self.state.common.connection.clone(),
                    mime_types,
                })
            }
            None => {
                info!("keyboard is empty");
                Err(Error::ClipboardEmpty)
            }
        }
    }
}
