//! PipeWire registry queries: enumerating input sources, resolving node
//! names, and setting or handing back the session manager's default source.
//! Each query opens its own short-lived PipeWire connection.

use crate::state::AudioDevice;
use pipewire as pw;
use pw::core::{CoreRc, PW_ID_CORE};
use pw::metadata::{Metadata, MetadataListener};
use pw::node::{Node, NodeListener};
use pw::properties::PropertiesBox;
use pw::proxy::ProxyT;
use pw::registry::GlobalObject;
use pw::spa::utils::result::AsyncSeq;
use pw::{context::ContextRc, main_loop::MainLoopRc, types::ObjectType};
use std::cell::RefCell;
use std::collections::HashSet;
use std::error::Error;
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

/// Channel count when the node doesn't say: stereo, matching PipeWire's
/// own default for unconfigured audio.
const FALLBACK_CHANNELS: u32 = 2;

/// Parse an `audio.channels` property value. Absent or unparsable means
/// "unknown" and yields the fallback; a literal zero is clamped to mono
/// rather than trusted.
fn parse_channel_count(raw: Option<&str>) -> u32 {
    raw.and_then(|s| s.parse::<u32>().ok())
        .map(|n| n.max(1))
        .unwrap_or(FALLBACK_CHANNELS)
}

/// The human-readable name for a source node.
///
/// An interface split into individual inputs gives every one the same
/// `node.nick` (the card, "EVO4") and distinguishes them only in
/// `node.description` ("EVO4 Mic 1 / Line 1"), so description wins.
///
/// A present-but-blank value is treated as absent rather than passed
/// through: it is not a name, and a nameless row prints as an empty column
/// that anything parsing `spectral devices` — the shell completions among
/// them — cannot tell from a short line.
fn display_name(description: Option<&str>, nick: Option<&str>) -> String {
    [description, nick]
        .into_iter()
        .flatten()
        .find(|value| !value.trim().is_empty())
        .unwrap_or("Unknown")
        .to_string()
}

/// One `Audio/Source` node with its identity and true channel count.
struct SourceNode {
    id: u32,
    node_name: String,
    display_name: String,
    channels: u32,
}

/// Enumerate every `Audio/Source` node and read its real channel count by
/// binding the node — `audio.channels` is never on the registry global,
/// only in the bound node's info props. Two-phase barrier on one transient
/// connection: the first `done` means all globals are seen and all binds
/// issued, so a second sync is queued behind every pending info event;
/// the second `done` means those events have all been delivered.
///
/// A node that dies between its global event and the bind keeps the
/// fallback count instead of failing the whole enumeration; any error on
/// the core or registry still aborts, because a wedged query here would
/// wedge the thread serving that client.
fn collect_source_nodes() -> Result<Vec<SourceNode>, Box<dyn Error>> {
    let mainloop = MainLoopRc::new(None)?;
    let context = ContextRc::new(&mainloop, None)?;
    let core = context.connect_rc(None)?;
    let registry = core.get_registry_rc()?;

    let found: Rc<RefCell<Vec<SourceNode>>> = Rc::new(RefCell::new(Vec::new()));
    // Proxies and listeners must outlive the loop: dropping either side
    // cancels the pending info event. Listener before proxy in the tuple —
    // fields drop in declaration order, and a listener unlinks its hook
    // from a list that `pw_proxy_destroy` has already freed if the proxy
    // goes first.
    let bindings: Rc<RefCell<Vec<(NodeListener, Node)>>> = Rc::new(RefCell::new(Vec::new()));
    let node_proxy_ids: Rc<RefCell<HashSet<u32>>> = Rc::new(RefCell::new(HashSet::new()));

    let registry_weak = registry.downgrade();
    let found_globals = found.clone();
    let bindings_globals = bindings.clone();
    let proxy_ids_globals = node_proxy_ids.clone();

    let _reg_listener = registry
        .add_listener_local()
        .global(move |global| {
            if global.type_ != ObjectType::Node {
                return;
            }
            let Some(props) = global.props.as_ref() else {
                return;
            };
            if props.get("media.class") != Some("Audio/Source") {
                return;
            }
            let Some(node_name) = props.get("node.name") else {
                return;
            };
            let display_name = display_name(props.get("node.description"), props.get("node.nick"));

            let index = {
                let mut entries = found_globals.borrow_mut();
                entries.push(SourceNode {
                    id: global.id,
                    node_name: node_name.to_string(),
                    display_name,
                    channels: FALLBACK_CHANNELS,
                });
                entries.len() - 1
            };

            let Some(registry) = registry_weak.upgrade() else {
                return;
            };
            // A failed bind (node already gone) leaves the fallback entry.
            let Ok(node) = registry.bind::<Node, _>(global) else {
                return;
            };
            proxy_ids_globals
                .borrow_mut()
                .insert(node.upcast_ref().id());
            let found_info = found_globals.clone();
            let listener = node
                .add_listener_local()
                .info(move |info| {
                    if let Some(props) = info.props()
                        && let Some(entry) = found_info.borrow_mut().get_mut(index)
                    {
                        entry.channels = parse_channel_count(props.get("audio.channels"));
                    }
                })
                .register();
            bindings_globals.borrow_mut().push((listener, node));
        })
        .register();

    // first: flushes registry globals (and, since binds are issued during
    // global delivery, orders them all before the second sync request).
    // second: flushes the info events those binds provoked.
    struct PendingSyncs {
        first: Option<AsyncSeq>,
        second: Option<AsyncSeq>,
    }
    let pending = Rc::new(RefCell::new(PendingSyncs {
        first: None,
        second: None,
    }));
    let error: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));

    let core_weak = core.downgrade();
    let loop_done = mainloop.clone();
    let pending_done = pending.clone();
    let error_done = error.clone();
    let loop_err = mainloop.clone();
    let error_err = error.clone();
    let proxy_ids_err = node_proxy_ids.clone();

    let _core_listener = core
        .add_listener_local()
        .done(move |id, seq| {
            if id != PW_ID_CORE {
                return;
            }
            let mut p = pending_done.borrow_mut();
            if p.first == Some(seq) {
                p.first = None;
                match core_weak.upgrade().map(|core| core.sync(0)) {
                    Some(Ok(second)) => p.second = Some(second),
                    _ => {
                        *error_done.borrow_mut() =
                            Some("PipeWire sync failed mid-enumeration".to_string());
                        loop_done.quit();
                    }
                }
            } else if p.second == Some(seq) {
                p.second = None;
                loop_done.quit();
            }
        })
        .error(move |id, _seq, res, message| {
            // A bound node dying mid-query is expected churn — its entry
            // keeps the fallback. Core/registry errors stay fatal.
            if proxy_ids_err.borrow().contains(&id) {
                return;
            }
            let mut slot = error_err.borrow_mut();
            if slot.is_none() {
                *slot = Some(format!("PipeWire error on object {id}: {res} {message}"));
            }
            loop_err.quit();
        })
        .register();

    pending.borrow_mut().first = Some(core.sync(0)?);
    mainloop.run();

    if let Some(msg) = error.borrow_mut().take() {
        return Err(msg.into());
    }
    let items = std::mem::take(&mut *found.borrow_mut());
    Ok(items)
}

/// Enumerates `Audio/Source` nodes with their true channel counts,
/// skipping monitor sources; display names prefer `node.description`
/// over the coarser `node.nick`.
pub fn get_input_devices() -> Result<Vec<AudioDevice>, Box<dyn Error>> {
    Ok(collect_source_nodes()?
        .into_iter()
        .filter(|node| !node.display_name.to_lowercase().contains("monitor"))
        .map(|node| AudioDevice {
            id: node.id,
            name: node.display_name,
            node_name: node.node_name,
            channels: node.channels,
        })
        .collect())
}

/// Resolve an `Audio/Source` node's `node.name` and true channel count by
/// id in one pass — enable needs both. Errors if the connection fails or no
/// such node has that id.
pub fn get_node_details(node_id: u32) -> Result<(String, u32), Box<dyn Error>> {
    collect_source_nodes()?
        .into_iter()
        .find(|node| node.id == node_id)
        .map(|node| (node.node_name, node.channels))
        .ok_or_else(|| format!("No Audio/Source node with id {node_id}").into())
}

/// The input the user or an application last asked for as the default. It
/// need not be present.
const CONFIGURED_SOURCE_KEY: &str = "default.configured.audio.source";
/// The input the session manager uses as the default now.
const CURRENT_SOURCE_KEY: &str = "default.audio.source";

/// How long [`hand_back_default_source`] waits for the session manager to
/// notice that the mic is gone, which normally takes a few milliseconds.
const FALLBACK_TIMEOUT: Duration = Duration::from_secs(1);
const FALLBACK_POLL: Duration = Duration::from_millis(20);

/// The node names under the two keys above.
#[derive(Debug, Default)]
struct DefaultInputs {
    configured: Option<String>,
    current: Option<String>,
}

impl DefaultInputs {
    /// Take in one metadata change. Without a value the key was removed, and
    /// without a key all of them were.
    fn record(&mut self, key: Option<&str>, value: Option<&str>) {
        let name = value
            .and_then(|json| serde_json::from_str::<serde_json::Value>(json).ok())
            .and_then(|value| Some(value.get("name")?.as_str()?.to_string()));
        match key {
            Some(CONFIGURED_SOURCE_KEY) => self.configured = name,
            Some(CURRENT_SOURCE_KEY) => self.current = name,
            Some(_) => {}
            None => *self = Self::default(),
        }
    }

    /// The input to configure in place of `mic`: the current one, or
    /// `fallback` when that is still the mic or nothing. `None` when the
    /// configured default is not the mic, so there is nothing to undo.
    fn replacement_for(&self, mic: &str, fallback: &str) -> Option<String> {
        if self.configured.as_deref() != Some(mic) {
            return None;
        }
        let current = self.current.as_deref().filter(|name| *name != mic);
        Some(current.unwrap_or(fallback).to_string())
    }
}

/// A transient connection to the session manager's "default" metadata, which
/// names the default input.
///
/// Fields drop in declaration order, and a listener has to go before what it
/// listens to.
struct DefaultMetadata {
    _property_listener: MetadataListener,
    metadata: Metadata,
    _core_listener: pw::core::Listener,
    core: CoreRc,
    mainloop: MainLoopRc,
    inputs: Rc<RefCell<DefaultInputs>>,
    pending: Rc<RefCell<Option<AsyncSeq>>>,
    error: Rc<RefCell<Option<String>>>,
}

impl DefaultMetadata {
    fn connect() -> Result<Self, Box<dyn Error>> {
        let mainloop = MainLoopRc::new(None)?;
        let context = ContextRc::new(&mainloop, None)?;
        let core = context.connect_rc(Some(super::manager_client_properties()))?;
        let registry = core.get_registry_rc()?;

        let found = Rc::new(RefCell::new(None::<GlobalObject<PropertiesBox>>));
        let found_global = found.clone();
        let _reg_listener = registry
            .add_listener_local()
            .global(move |global| {
                if global.type_ == ObjectType::Metadata
                    && let Some(props) = &global.props
                    && props.get("metadata.name") == Some("default")
                {
                    *found_global.borrow_mut() = Some(global.to_owned());
                }
            })
            .register();

        let pending = Rc::new(RefCell::new(None::<AsyncSeq>));
        let error = Rc::new(RefCell::new(None::<String>));
        let loop_done = mainloop.clone();
        let pending_done = pending.clone();
        // Without an error path out of the loop, a connection that dies
        // mid-roundtrip hangs this thread forever.
        let loop_err = mainloop.clone();
        let error_err = error.clone();
        let core_listener = core
            .add_listener_local()
            .done(move |id, seq| {
                if id == PW_ID_CORE && *pending_done.borrow() == Some(seq) {
                    *pending_done.borrow_mut() = None;
                    loop_done.quit();
                }
            })
            .error(move |id, _seq, res, message| {
                let mut slot = error_err.borrow_mut();
                if slot.is_none() {
                    *slot = Some(format!("PipeWire error on object {id}: {res} {message}"));
                }
                loop_err.quit();
            })
            .register();

        roundtrip(&core, &mainloop, &pending, &error)?;
        let global = found
            .borrow_mut()
            .take()
            .ok_or("no \"default\" metadata object found (is a session manager running?)")?;
        let metadata: Metadata = registry.bind(&global)?;

        let inputs = Rc::new(RefCell::new(DefaultInputs::default()));
        let inputs_changed = inputs.clone();
        let property_listener = metadata
            .add_listener_local()
            .property(move |subject, key, _type, value| {
                if subject == PW_ID_CORE {
                    inputs_changed.borrow_mut().record(key, value);
                }
                0
            })
            .register();

        let connection = Self {
            _property_listener: property_listener,
            metadata,
            _core_listener: core_listener,
            core,
            mainloop,
            inputs,
            pending,
            error,
        };
        // The values that are already set arrive as changes.
        connection.roundtrip()?;
        Ok(connection)
    }

    fn roundtrip(&self) -> Result<(), Box<dyn Error>> {
        roundtrip(&self.core, &self.mainloop, &self.pending, &self.error)
    }

    /// Set the configured default input, flushed before this returns.
    fn configure(&self, node_name: &str) -> Result<(), Box<dyn Error>> {
        self.metadata.set_property(
            PW_ID_CORE,
            CONFIGURED_SOURCE_KEY,
            Some("Spa:String:JSON"),
            Some(&serde_json::json!({ "name": node_name }).to_string()),
        );
        self.roundtrip()
    }
}

/// Run the loop until PipeWire has answered everything sent so far.
fn roundtrip(
    core: &CoreRc,
    mainloop: &MainLoopRc,
    pending: &RefCell<Option<AsyncSeq>>,
    error: &RefCell<Option<String>>,
) -> Result<(), Box<dyn Error>> {
    *pending.borrow_mut() = Some(core.sync(0)?);
    mainloop.run();
    match error.borrow_mut().take() {
        Some(msg) => Err(msg.into()),
        None => Ok(()),
    }
}

/// Point the configured default input at `node_name` — the persisted
/// equivalent of `wpctl set-default`. WirePlumber stores the value and
/// re-applies it whenever a node with that name (re)appears.
pub fn set_default_source(node_name: &str) -> Result<(), Box<dyn Error>> {
    DefaultMetadata::connect()?.configure(node_name)
}

/// Undo [`set_default_source`] for `mic_name`, whose node must be gone: make
/// the input the session manager fell back to the configured default, or
/// `fallback` if it falls back to none in time. Does nothing when something
/// else has been configured since.
///
/// Another input has to be configured in its place. WirePlumber remembers
/// every configured default, most recent first, so a mic that merely stops
/// setting itself takes the default again when it next appears, and removing
/// the key would erase the user's whole history.
pub fn hand_back_default_source(mic_name: &str, fallback: &str) -> Result<(), Box<dyn Error>> {
    let connection = DefaultMetadata::connect()?;
    let deadline = Instant::now() + FALLBACK_TIMEOUT;
    while connection.inputs.borrow().current.as_deref() == Some(mic_name)
        && Instant::now() < deadline
    {
        thread::sleep(FALLBACK_POLL);
        connection.roundtrip()?;
    }
    let replacement = connection
        .inputs
        .borrow()
        .replacement_for(mic_name, fallback);
    match replacement {
        Some(input) => connection.configure(&input),
        None => Ok(()),
    }
}

/// Resolve an `Audio/Source` node's current registry id and true channel
/// count by its `node.name`. Ids are scoped to one PipeWire instance, so
/// the name is the durable handle. A missing node is `Ok(None)`, not an
/// error.
pub fn find_node(node_name: &str) -> Result<Option<(u32, u32)>, Box<dyn Error>> {
    Ok(collect_source_nodes()?
        .into_iter()
        .find(|node| node.node_name == node_name)
        .map(|node| (node.id, node.channels)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_count_parsing_reads_clamps_zero_and_falls_back() {
        let cases: [(Option<&str>, u32); 9] = [
            (None, 2),
            (Some("1"), 1),
            (Some("2"), 2),
            (Some("8"), 8),
            (Some("16"), 16),
            (Some("0"), 1),
            (Some(""), 2),
            (Some("abc"), 2),
            (Some("-1"), 2),
        ];
        for (raw, expected) in cases {
            assert_eq!(parse_channel_count(raw), expected, "raw {raw:?}");
        }
    }

    #[test]
    fn the_default_goes_back_only_from_the_mic_and_never_to_it() {
        let cases = [
            // The user picked another input since: not ours to change.
            (Some("webcam"), Some("webcam"), None),
            (None, Some("webcam"), None),
            // The mic holds it: back to what the session manager fell back to.
            (Some("mic"), Some("webcam"), Some("webcam")),
            // It fell back to nothing, or has not noticed the mic is gone.
            (Some("mic"), None, Some("headset")),
            (Some("mic"), Some("mic"), Some("headset")),
        ];
        for (configured, current, expected) in cases {
            let inputs = DefaultInputs {
                configured: configured.map(str::to_string),
                current: current.map(str::to_string),
            };
            assert_eq!(
                inputs.replacement_for("mic", "headset").as_deref(),
                expected,
                "{inputs:?}"
            );
        }
    }

    #[test]
    fn default_inputs_follow_metadata_changes_and_removals() {
        let mut inputs = DefaultInputs::default();
        inputs.record(Some(CONFIGURED_SOURCE_KEY), Some(r#"{"name":"mic"}"#));
        inputs.record(Some(CURRENT_SOURCE_KEY), Some(r#"{ "name": "webcam" }"#));
        inputs.record(Some("default.audio.sink"), Some(r#"{"name":"speakers"}"#));
        assert_eq!(inputs.configured.as_deref(), Some("mic"));
        assert_eq!(inputs.current.as_deref(), Some("webcam"));

        inputs.record(Some(CURRENT_SOURCE_KEY), None);
        assert_eq!(inputs.current, None);
        inputs.record(Some(CONFIGURED_SOURCE_KEY), Some("not json"));
        assert_eq!(inputs.configured, None);

        inputs.record(Some(CURRENT_SOURCE_KEY), Some(r#"{"name":"webcam"}"#));
        inputs.record(None, None);
        assert_eq!(inputs.current, None);
    }

    #[test]
    fn a_blank_display_name_falls_through_to_the_next_source() {
        let cases: [(Option<&str>, Option<&str>, &str); 7] = [
            (Some("EVO4 Mic 1"), Some("EVO4"), "EVO4 Mic 1"),
            (None, Some("EVO4"), "EVO4"),
            (None, None, "Unknown"),
            // Advertised but empty is not a name.
            (Some(""), Some("EVO4"), "EVO4"),
            (Some("   "), Some("EVO4"), "EVO4"),
            (Some(""), Some(""), "Unknown"),
            (Some(""), None, "Unknown"),
        ];
        for (description, nick, expected) in cases {
            assert_eq!(
                display_name(description, nick),
                expected,
                "description {description:?}, nick {nick:?}"
            );
        }
    }
}
