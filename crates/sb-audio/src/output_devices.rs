//! Output device enumeration and target routing (ADR-0052).
//!
//! A selected output target is an [`OutputRoute`]: the sink's node name plus the channel
//! positions the stream's leading channels map onto. Routing needs no virtual sinks or
//! filter-chains — two stream properties do it (`target.object` = the sink's node *name*,
//! never a numeric id, which the session manager ignores; and the format's position
//! array), proven by silent probes on a live 4-channel rig: a 2-channel stream at position
//! [AUX2, AUX3] negotiates directly into the 4-channel sink, whose audioconvert maps by
//! channel position.
//!
//! Target ids crossing the [`OutputDevices`](sb_core::OutputDevices) port are opaque
//! strings encoding the node name and the position names; this module owns that encoding.

#[cfg(feature = "pipewire-output")]
use sb_core::OutputTarget;

/// A selected output route (ADR-0052). `node_name: None` is the default routing: no target
/// property, the session manager chooses the sink. Only the PipeWire build routes outputs;
/// the fake engine renders into memory.
#[cfg(feature = "pipewire-output")]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct OutputRoute {
    /// The sink's node name to connect to; `None` for the default routing.
    pub node_name: Option<String>,
    /// SPA channel position names (e.g. "FL", "AUX2") for the stream's leading channels;
    /// `None` keeps the engine's default positions. A mono stream takes the first name.
    pub positions: Option<Vec<String>>,
}

/// The separator between the node name and the position list in a target id: the unit
/// separator, which cannot appear in a PipeWire node name.
#[cfg(feature = "pipewire-output")]
const ID_SEP: char = '\u{1f}';

/// Encodes a target id (ADR-0052): the node name, then the position names after [`ID_SEP`].
/// A whole-device target (no pair) is just the node name.
#[cfg(feature = "pipewire-output")]
pub(crate) fn encode_id(node_name: &str, positions: &[String]) -> String {
    if positions.is_empty() {
        node_name.to_owned()
    } else {
        format!("{node_name}{ID_SEP}{}", positions.join(","))
    }
}

/// Decodes a target id back into a route. Returns `None` for a malformed id (empty node
/// name or an empty position list after the separator).
#[cfg(feature = "pipewire-output")]
pub(crate) fn decode_id(id: &str) -> Option<OutputRoute> {
    let (name, positions) = match id.split_once(ID_SEP) {
        Some((name, list)) if !list.is_empty() => (
            name,
            Some(list.split(',').map(str::to_owned).collect::<Vec<_>>()),
        ),
        Some((name, _)) => (name, None),
        None => (id, None),
    };
    if name.is_empty() {
        return None;
    }
    Some(OutputRoute {
        node_name: Some(name.to_owned()),
        positions,
    })
}

/// The targets one sink contributes (ADR-0052): a stereo or position-less sink contributes
/// one whole-device target; a multi-channel sink contributes one target per consecutive
/// channel pair, labelled by 1-based channel numbers. A trailing odd channel becomes a
/// single-channel target.
#[cfg(feature = "pipewire-output")]
pub(crate) fn targets_for_sink(
    node_name: &str,
    device: &str,
    positions: &[String],
) -> Vec<OutputTarget> {
    if positions.len() <= 2 {
        return vec![OutputTarget {
            id: encode_id(node_name, &[]),
            device: device.to_owned(),
            channels: None,
        }];
    }
    positions
        .chunks(2)
        .enumerate()
        .map(|(i, pair)| OutputTarget {
            id: encode_id(node_name, pair),
            device: device.to_owned(),
            channels: Some((2 * i as u32 + 1, 2 * i as u32 + pair.len() as u32)),
        })
        .collect()
}

/// Parses an `audio.position` property value ("[ AUX0, AUX1 ]") into position names.
#[cfg(feature = "pipewire-output")]
pub(crate) fn parse_position_list(value: &str) -> Vec<String> {
    value
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Maps a channel position name to its SPA id for the format pod. Named channels come
/// from the spa audio header's enum; `AUX<n>` is the aux range base plus n.
#[cfg(feature = "pipewire-output")]
pub(crate) fn channel_id(name: &str) -> Option<u32> {
    use spa_sys::*;
    Some(match name {
        "UNKNOWN" => SPA_AUDIO_CHANNEL_UNKNOWN,
        "NA" => SPA_AUDIO_CHANNEL_NA,
        "MONO" => SPA_AUDIO_CHANNEL_MONO,
        "FL" => SPA_AUDIO_CHANNEL_FL,
        "FR" => SPA_AUDIO_CHANNEL_FR,
        "FC" => SPA_AUDIO_CHANNEL_FC,
        "LFE" => SPA_AUDIO_CHANNEL_LFE,
        "SL" => SPA_AUDIO_CHANNEL_SL,
        "SR" => SPA_AUDIO_CHANNEL_SR,
        "FLC" => SPA_AUDIO_CHANNEL_FLC,
        "FRC" => SPA_AUDIO_CHANNEL_FRC,
        "RC" => SPA_AUDIO_CHANNEL_RC,
        "RL" => SPA_AUDIO_CHANNEL_RL,
        "RR" => SPA_AUDIO_CHANNEL_RR,
        "TC" => SPA_AUDIO_CHANNEL_TC,
        "TFL" => SPA_AUDIO_CHANNEL_TFL,
        "TFC" => SPA_AUDIO_CHANNEL_TFC,
        "TFR" => SPA_AUDIO_CHANNEL_TFR,
        "TRL" => SPA_AUDIO_CHANNEL_TRL,
        "TRC" => SPA_AUDIO_CHANNEL_TRC,
        "TRR" => SPA_AUDIO_CHANNEL_TRR,
        "RLC" => SPA_AUDIO_CHANNEL_RLC,
        "RRC" => SPA_AUDIO_CHANNEL_RRC,
        "FLW" => SPA_AUDIO_CHANNEL_FLW,
        "FRW" => SPA_AUDIO_CHANNEL_FRW,
        "LFE2" => SPA_AUDIO_CHANNEL_LFE2,
        "FLH" => SPA_AUDIO_CHANNEL_FLH,
        "FCH" => SPA_AUDIO_CHANNEL_FCH,
        "FRH" => SPA_AUDIO_CHANNEL_FRH,
        "TFLC" => SPA_AUDIO_CHANNEL_TFLC,
        "TFRC" => SPA_AUDIO_CHANNEL_TFRC,
        "TSL" => SPA_AUDIO_CHANNEL_TSL,
        "TSR" => SPA_AUDIO_CHANNEL_TSR,
        "LLFE" => SPA_AUDIO_CHANNEL_LLFE,
        "RLFE" => SPA_AUDIO_CHANNEL_RLFE,
        "BC" => SPA_AUDIO_CHANNEL_BC,
        "BLC" => SPA_AUDIO_CHANNEL_BLC,
        "BRC" => SPA_AUDIO_CHANNEL_BRC,
        _ => {
            let n = name
                .strip_prefix("AUX")
                .and_then(|digits| digits.parse::<u32>().ok())?;
            if n > 63 {
                return None;
            }
            SPA_AUDIO_CHANNEL_AUX0 + n
        }
    })
}

/// Enumerates the session's output targets (ADR-0052) with a short-lived registry
/// roundtrip on the calling thread: a fresh mainloop, context and core connection, so the
/// output thread's mainloop is never blocked. Runs on a spawned thread (the port's calls
/// return at once). Fails when the daemon is unreachable or does not answer the roundtrip
/// within the watchdog window.
///
/// Two phases on one connection: the registry globals identify the `Audio/Sink` nodes,
/// then each sink node is bound and its info props read — `audio.position` lives in the
/// node info, not in the registry global (verified against the live daemon: globals carry
/// no position list, so reading only globals would flatten every device to one target).
#[cfg(feature = "pipewire-output")]
pub(crate) fn enumerate() -> Result<Vec<OutputTarget>, String> {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use std::time::Duration;

    use pipewire as pw;
    use pw::properties::PropertiesBox;
    use pw::registry::GlobalObject;

    /// The roundtrip watchdog: a daemon that never answers must not hang the thread.
    const ROUNDTRIP_TIMEOUT: Duration = Duration::from_secs(3);

    /// What the enumeration collected about one sink.
    struct Sink {
        node_name: String,
        device: String,
        positions: Vec<String>,
    }

    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)
        .map_err(|e| format!("cannot create the PipeWire main loop: {e}"))?;
    let context = pw::context::ContextRc::new(&mainloop, None)
        .map_err(|e| format!("cannot create the PipeWire context: {e}"))?;
    let core = context
        .connect_rc(None)
        .map_err(|e| format!("cannot connect to the PipeWire daemon: {e}"))?;
    let registry = core
        .get_registry_rc()
        .map_err(|e| format!("cannot bind the PipeWire registry: {e}"))?;

    let globals: Rc<RefCell<Vec<GlobalObject<PropertiesBox>>>> = Rc::new(RefCell::new(Vec::new()));
    let sinks: Rc<RefCell<Vec<Sink>>> = Rc::new(RefCell::new(Vec::new()));
    // Keeps the bound nodes and their listeners alive until the roundtrip ends.
    let bound: Rc<RefCell<Vec<(pw::node::Node, pw::node::NodeListener)>>> =
        Rc::new(RefCell::new(Vec::new()));

    let _registry_listener = {
        let globals = globals.clone();
        registry
            .add_listener_local()
            .global(move |global| {
                let Some(props) = global.props else { return };
                if props.get("media.class") != Some("Audio/Sink") {
                    return;
                }
                globals.borrow_mut().push(global.to_owned());
            })
            .register()
    };

    // Phase machine on the core's done event: phase 0 means the globals are complete, so
    // bind each sink node and listen for its info; phase 1 means the info is complete.
    let phase = Rc::new(Cell::new(0u8));
    let answered = Rc::new(Cell::new(false));
    let _core_listener = {
        let ml = mainloop.clone();
        let core_cl = core.clone();
        let registry = registry.clone();
        let globals = globals.clone();
        let sinks = sinks.clone();
        let bound = bound.clone();
        let phase = phase.clone();
        let answered = answered.clone();
        core.add_listener_local()
            .done(move |_id, _seq| {
                if phase.get() == 0 {
                    phase.set(1);
                    for global in globals.borrow().iter() {
                        let Ok(node) = registry.bind::<pw::node::Node, _>(global) else {
                            continue;
                        };
                        let listener = {
                            let sinks = sinks.clone();
                            node.add_listener_local()
                                .info(move |info| {
                                    let Some(props) = info.props() else { return };
                                    let Some(node_name) = props.get("node.name") else {
                                        return;
                                    };
                                    if sinks.borrow().iter().any(|s| s.node_name == node_name) {
                                        return;
                                    }
                                    let device = props
                                        .get("node.description")
                                        .or_else(|| props.get("node.nick"))
                                        .unwrap_or(node_name);
                                    let positions = props
                                        .get("audio.position")
                                        .map(parse_position_list)
                                        .unwrap_or_default();
                                    sinks.borrow_mut().push(Sink {
                                        node_name: node_name.to_owned(),
                                        device: device.to_owned(),
                                        positions,
                                    });
                                })
                                .register()
                        };
                        bound.borrow_mut().push((node, listener));
                    }
                    let _ = core_cl.sync(2);
                } else {
                    answered.set(true);
                    ml.quit();
                }
            })
            .register()
    };
    let _watchdog = {
        let ml = mainloop.clone();
        let timer = mainloop.loop_().add_timer(move |_expirations| ml.quit());
        timer
            .update_timer(Some(ROUNDTRIP_TIMEOUT), None)
            .into_sync_result()
            .map_err(|e| format!("cannot arm the enumeration watchdog: {e}"))?;
        timer
    };
    core.sync(1)
        .map_err(|e| format!("cannot request the registry roundtrip: {e}"))?;
    mainloop.run();

    if !answered.get() {
        return Err("the audio server did not answer the output enumeration".to_owned());
    }
    let mut targets = Vec::new();
    for sink in sinks.borrow().iter() {
        targets.extend(targets_for_sink(
            &sink.node_name,
            &sink.device,
            &sink.positions,
        ));
    }
    targets.sort_by(|a, b| {
        (a.device.to_lowercase(), a.channels).cmp(&(b.device.to_lowercase(), b.channels))
    });
    Ok(targets)
}

#[cfg(all(test, feature = "pipewire-output"))]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn id_round_trip_preserves_the_node_name_and_positions() {
        let positions = names(&["AUX2", "AUX3"]);
        let id = encode_id("alsa_output.example", &positions);
        let route = decode_id(&id).expect("a valid id");
        assert_eq!(route.node_name.as_deref(), Some("alsa_output.example"));
        assert_eq!(route.positions, Some(positions));
    }

    #[test]
    fn a_whole_device_id_has_no_positions() {
        let route = decode_id("alsa_output.example").expect("a valid id");
        assert_eq!(route.node_name.as_deref(), Some("alsa_output.example"));
        assert_eq!(route.positions, None);
    }

    #[test]
    fn malformed_ids_are_rejected() {
        assert_eq!(decode_id(""), None);
        assert_eq!(decode_id("\u{1f}AUX2"), None, "empty node name");
    }

    #[test]
    fn a_stereo_sink_contributes_one_whole_device_target() {
        let targets = targets_for_sink("node", "Yeti Nano", &names(&["FL", "FR"]));
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].device, "Yeti Nano");
        assert_eq!(targets[0].channels, None);
        assert_eq!(decode_id(&targets[0].id).unwrap().positions, None);
    }

    #[test]
    fn a_four_channel_sink_contributes_one_target_per_pair() {
        let positions = names(&["AUX0", "AUX1", "AUX2", "AUX3"]);
        let targets = targets_for_sink("node", "EP-136", &positions);
        assert_eq!(targets.len(), 2);
        assert_eq!(targets[0].channels, Some((1, 2)));
        assert_eq!(targets[1].channels, Some((3, 4)));
        let second = decode_id(&targets[1].id).unwrap();
        assert_eq!(second.positions, Some(names(&["AUX2", "AUX3"])));
    }

    #[test]
    fn a_trailing_odd_channel_becomes_a_single_channel_target() {
        let positions = names(&["FL", "FR", "FC"]);
        let targets = targets_for_sink("node", "Tri", &positions);
        assert_eq!(targets.len(), 2);
        assert_eq!(targets[1].channels, Some((3, 3)));
        assert_eq!(
            decode_id(&targets[1].id).unwrap().positions,
            Some(names(&["FC"]))
        );
    }

    #[test]
    fn position_lists_parse_from_the_property_format() {
        assert_eq!(
            parse_position_list("[ AUX0, AUX1, AUX2, AUX3 ]"),
            names(&["AUX0", "AUX1", "AUX2", "AUX3"])
        );
        assert_eq!(parse_position_list("FL,FR"), names(&["FL", "FR"]));
        assert_eq!(parse_position_list("[]"), Vec::<String>::new());
    }

    #[cfg(feature = "pipewire-output")]
    #[test]
    fn channel_names_map_to_their_spa_ids() {
        assert_eq!(channel_id("FL"), Some(spa_sys::SPA_AUDIO_CHANNEL_FL));
        assert_eq!(channel_id("AUX2"), Some(spa_sys::SPA_AUDIO_CHANNEL_AUX2));
        assert_eq!(channel_id("AUX0"), Some(spa_sys::SPA_AUDIO_CHANNEL_AUX0));
        assert_eq!(
            channel_id("AUX63"),
            Some(spa_sys::SPA_AUDIO_CHANNEL_AUX0 + 63)
        );
        assert_eq!(channel_id("AUX64"), None, "beyond the aux range");
        assert_eq!(channel_id("NOPE"), None);
    }
}
