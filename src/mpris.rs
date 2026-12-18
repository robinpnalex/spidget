use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use zbus::blocking::{fdo::DBusProxy, Connection, MessageIterator};
use zbus::names::{BusName, InterfaceName, MemberName};
use zbus::zvariant::{ObjectPath, OwnedValue, Value};
use zbus::MatchRule;

use crate::state::{PlayerState, TrackInfo};

const MPRIS_PATH: &str = "/org/mpris/MediaPlayer2";
const MPRIS_PLAYER_IFACE: &str = "org.mpris.MediaPlayer2.Player";
const PROPS_IFACE: &str = "org.freedesktop.DBus.Properties";

#[derive(Debug)]
pub enum MprisCmd {
    PlayPause,
    Next,
    Previous,
    SeekFraction(f64),
    ToggleShuffle,
    CycleLoop,
    SetVolume(f64),
    AdjustVolume(f64),
    Refresh,
}

#[derive(Clone, Debug)]
pub struct MprisUpdate {
    pub state: PlayerState,
    pub track_changed: bool,
}

pub struct MprisHandle {
    pub cmd_tx: Sender<MprisCmd>,
    pub update_rx: Receiver<MprisUpdate>,
}

pub fn normalize_art_url(url: &str) -> String {
    if let Some(rest) = url.strip_prefix("https://open.spotify.com/image/") {
        format!("https://i.scdn.co/image/{rest}")
    } else {
        url.to_string()
    }
}

pub fn spawn_mpris(wake_fn: Box<dyn Fn() + Send + Sync>) -> MprisHandle {
    let (cmd_tx, cmd_rx) = mpsc::channel::<MprisCmd>();
    let (update_tx, update_rx) = mpsc::channel::<MprisUpdate>();

    // Signal listener thread: wakes the worker immediately on MPRIS / D-Bus events
    let sig_tx = cmd_tx.clone();
    thread::spawn(move || {
        let Ok(conn) = Connection::session() else {
            return;
        };
        let Ok(dbus) = DBusProxy::new(&conn) else {
            return;
        };
        let rules = [
            MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .interface(PROPS_IFACE)
                .ok()
                .and_then(|b| b.member("PropertiesChanged").ok())
                .and_then(|b| b.path(MPRIS_PATH).ok())
                .map(|b| b.build()),
            MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .interface(MPRIS_PLAYER_IFACE)
                .ok()
                .and_then(|b| b.member("Seeked").ok())
                .and_then(|b| b.path(MPRIS_PATH).ok())
                .map(|b| b.build()),
            MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .interface("org.freedesktop.DBus")
                .ok()
                .and_then(|b| b.member("NameOwnerChanged").ok())
                .map(|b| b.build()),
        ];
        for rule in rules.into_iter().flatten() {
            let _ = dbus.add_match_rule(rule);
        }

        let iter = MessageIterator::from(&conn);
        for msg in iter.flatten() {
            let hdr = msg.header();
            let member = hdr.member().map(|m| m.as_str()).unwrap_or("");
            if member == "NameOwnerChanged" {
                if let Ok((name, _, _)) = msg.body().deserialize::<(String, String, String)>() {
                    if !name.starts_with("org.mpris.MediaPlayer2.") {
                        continue;
                    }
                } else {
                    continue;
                }
            }
            if sig_tx.send(MprisCmd::Refresh).is_err() {
                break;
            }
        }
    });

    // Main MPRIS worker thread
    thread::spawn(move || {
        let Ok(conn) = Connection::session() else {
            return;
        };
        let mut state = PlayerState::default();
        let mut last_track_key = String::new();
        let mut last_sync = Instant::now();

        refresh_state(
            &conn,
            &mut state,
            &mut last_track_key,
            &update_tx,
            &*wake_fn,
        );

        loop {
            // Only wake up periodically when actively playing (3s position sync)
            let timeout = if state.is_playing() {
                Duration::from_millis(2500)
            } else {
                Duration::from_secs(30)
            };

            match cmd_rx.recv_timeout(timeout) {
                Ok(cmd) => {
                    // Drain coalesced Refresh commands so rapid signals don't pile up
                    let mut need_refresh = matches!(cmd, MprisCmd::Refresh);
                    if !need_refresh {
                        handle_cmd(&conn, &mut state, cmd);
                        let _ = update_tx.send(MprisUpdate {
                            state: state.clone(),
                            track_changed: false,
                        });
                        wake_fn();
                    }
                    while let Ok(next_cmd) = cmd_rx.try_recv() {
                        if matches!(next_cmd, MprisCmd::Refresh) {
                            need_refresh = true;
                        } else {
                            handle_cmd(&conn, &mut state, next_cmd);
                        }
                    }
                    if need_refresh {
                        refresh_state(
                            &conn,
                            &mut state,
                            &mut last_track_key,
                            &update_tx,
                            &*wake_fn,
                        );
                        last_sync = Instant::now();
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if state.is_playing() && last_sync.elapsed() >= Duration::from_secs(2) {
                        if let Some(pos) = get_position(&conn, &state.bus_name) {
                            state.position_us = pos;
                            state.position_at = Instant::now();
                            let _ = update_tx.send(MprisUpdate {
                                state: state.clone(),
                                track_changed: false,
                            });
                            wake_fn();
                        }
                        last_sync = Instant::now();
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    });

    MprisHandle { cmd_tx, update_rx }
}

fn pick_best_player(conn: &Connection) -> Option<String> {
    let dbus = DBusProxy::new(conn).ok()?;
    let names = dbus.list_names().ok()?;
    let mpris: Vec<String> = names
        .into_iter()
        .map(|n| n.to_string())
        .filter(|n| n.starts_with("org.mpris.MediaPlayer2."))
        .collect();
    if mpris.is_empty() {
        return None;
    }
    if let Some(sp) = mpris.iter().find(|n| n.to_lowercase().contains("spotify")) {
        return Some(sp.clone());
    }
    Some(mpris[0].clone())
}

fn refresh_state(
    conn: &Connection,
    state: &mut PlayerState,
    last_track_key: &mut String,
    update_tx: &Sender<MprisUpdate>,
    wake_fn: &(dyn Fn() + Send + Sync),
) {
    let Some(bus_name) = pick_best_player(conn) else {
        let was_conn = state.connected;
        *state = PlayerState::default();
        last_track_key.clear();
        if was_conn {
            let _ = update_tx.send(MprisUpdate {
                state: state.clone(),
                track_changed: true,
            });
            wake_fn();
        }
        return;
    };

    state.bus_name = bus_name.clone();
    state.connected = true;

    let Ok(dest) = BusName::try_from(bus_name.as_str()) else {
        return;
    };
    let Ok(path) = ObjectPath::try_from(MPRIS_PATH) else {
        return;
    };
    let Ok(iface) = InterfaceName::try_from(PROPS_IFACE) else {
        return;
    };
    let Ok(member) = MemberName::try_from("GetAll") else {
        return;
    };

    let Ok(reply) = conn.call_method(
        Some(dest),
        path,
        Some(iface),
        member,
        &(MPRIS_PLAYER_IFACE,),
    ) else {
        return;
    };
    let Ok(props) = reply.body().deserialize::<HashMap<String, OwnedValue>>() else {
        return;
    };

    let mut track_changed = false;

    if let Some(v) = props.get("PlaybackStatus") {
        if let Ok(s) = <&str>::try_from(v) {
            if state.is_playing() && s != "Playing" {
                state.position_us = (state.current_position_sec() * 1_000_000.0) as i64;
                state.position_at = Instant::now();
            }
            state.playback_status = s.to_string();
            if s == "Playing" {
                state.position_at = Instant::now();
            }
        }
    }

    if let Some(v) = props.get("Position") {
        if let Ok(p) = i64::try_from(v) {
            state.position_us = p;
            state.position_at = Instant::now();
        }
    } else if let Some(p) = get_position(conn, &state.bus_name) {
        state.position_us = p;
        state.position_at = Instant::now();
    }

    if let Some(v) = props.get("Shuffle") {
        if let Ok(b) = bool::try_from(v) {
            state.shuffle = b;
        }
    }

    if let Some(v) = props.get("LoopStatus") {
        if let Ok(s) = <&str>::try_from(v) {
            state.loop_status = s.to_string();
        }
    }

    if let Some(v) = props.get("Volume") {
        if let Ok(vol) = f64::try_from(v) {
            state.volume = vol.clamp(0.0, 1.0);
        }
    }

    if let Some(v) = props.get("Metadata") {
        if let Ok(meta) = HashMap::<String, OwnedValue>::try_from(v.clone()) {
            let track = parse_metadata(&meta);
            let key = track.key();
            if key != *last_track_key {
                track_changed = true;
                *last_track_key = key;
                state.position_us = get_position(conn, &state.bus_name).unwrap_or(0);
                state.position_at = Instant::now();
            }
            state.track = track;
        }
    }

    let _ = update_tx.send(MprisUpdate {
        state: state.clone(),
        track_changed,
    });
    wake_fn();
}

fn parse_metadata(meta: &HashMap<String, OwnedValue>) -> TrackInfo {
    let get_str = |k: &str| -> String {
        meta.get(k)
            .and_then(|v| <&str>::try_from(v).ok())
            .map(String::from)
            .or_else(|| {
                meta.get(k)
                    .and_then(|v| ObjectPath::try_from(v.clone()).ok())
                    .map(|p| p.to_string())
            })
            .unwrap_or_default()
    };

    let artist = meta
        .get("xesam:artist")
        .and_then(|v| Vec::<String>::try_from(v.clone()).ok())
        .map(|list| {
            list.into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_else(|| get_str("xesam:artist"));

    let duration_us = meta
        .get("mpris:length")
        .and_then(|v| {
            i64::try_from(v)
                .ok()
                .or_else(|| u64::try_from(v).ok().map(|u| u as i64))
        })
        .unwrap_or(0);

    TrackInfo {
        track_id: get_str("mpris:trackid"),
        title: get_str("xesam:title"),
        artist,
        album: get_str("xesam:album"),
        art_url: normalize_art_url(&get_str("mpris:artUrl")),
        duration_us,
    }
}

fn get_position(conn: &Connection, bus_name: &str) -> Option<i64> {
    if bus_name.is_empty() {
        return None;
    }
    let dest = BusName::try_from(bus_name).ok()?;
    let path = ObjectPath::try_from(MPRIS_PATH).ok()?;
    let iface = InterfaceName::try_from(PROPS_IFACE).ok()?;
    let member = MemberName::try_from("Get").ok()?;
    let reply = conn
        .call_method(
            Some(dest),
            path,
            Some(iface),
            member,
            &(MPRIS_PLAYER_IFACE, "Position"),
        )
        .ok()?;
    let val: OwnedValue = reply.body().deserialize().ok()?;
    i64::try_from(&val).ok()
}

fn call_player_noargs(conn: &Connection, bus_name: &str, method: &str) {
    if bus_name.is_empty() {
        return;
    }
    let (Ok(dest), Ok(path), Ok(iface), Ok(member)) = (
        BusName::try_from(bus_name),
        ObjectPath::try_from(MPRIS_PATH),
        InterfaceName::try_from(MPRIS_PLAYER_IFACE),
        MemberName::try_from(method),
    ) else {
        return;
    };
    let _ = conn.call_method(Some(dest), path, Some(iface), member, &());
}

fn set_player_prop(conn: &Connection, bus_name: &str, prop: &str, val: Value<'_>) {
    if bus_name.is_empty() {
        return;
    }
    let (Ok(dest), Ok(path), Ok(iface), Ok(member)) = (
        BusName::try_from(bus_name),
        ObjectPath::try_from(MPRIS_PATH),
        InterfaceName::try_from(PROPS_IFACE),
        MemberName::try_from("Set"),
    ) else {
        return;
    };
    let _ = conn.call_method(
        Some(dest),
        path,
        Some(iface),
        member,
        &(MPRIS_PLAYER_IFACE, prop, val),
    );
}

fn handle_cmd(conn: &Connection, state: &mut PlayerState, cmd: MprisCmd) {
    if !state.connected || state.bus_name.is_empty() {
        return;
    }
    match cmd {
        MprisCmd::PlayPause => {
            call_player_noargs(conn, &state.bus_name, "PlayPause");
        }
        MprisCmd::Next => {
            call_player_noargs(conn, &state.bus_name, "Next");
        }
        MprisCmd::Previous => {
            call_player_noargs(conn, &state.bus_name, "Previous");
        }
        MprisCmd::SeekFraction(frac) => {
            let dur = state.track.duration_us;
            if dur <= 0 {
                return;
            }
            let target_us = ((dur as f64) * frac.clamp(0.0, 1.0)) as i64;
            let (Ok(dest), Ok(path), Ok(iface)) = (
                BusName::try_from(state.bus_name.as_str()),
                ObjectPath::try_from(MPRIS_PATH),
                InterfaceName::try_from(MPRIS_PLAYER_IFACE),
            ) else {
                return;
            };
            if let Ok(track_path) = ObjectPath::try_from(state.track.track_id.as_str()) {
                if let Ok(member) = MemberName::try_from("SetPosition") {
                    let _ = conn.call_method(
                        Some(dest),
                        path,
                        Some(iface),
                        member,
                        &(track_path, target_us),
                    );
                }
            } else if let Ok(member) = MemberName::try_from("Seek") {
                let delta = target_us - (state.current_position_sec() * 1_000_000.0) as i64;
                let _ = conn.call_method(Some(dest), path, Some(iface), member, &(delta,));
            }
            state.position_us = target_us;
            state.position_at = Instant::now();
        }
        MprisCmd::ToggleShuffle => {
            state.shuffle = !state.shuffle;
            set_player_prop(conn, &state.bus_name, "Shuffle", Value::from(state.shuffle));
        }
        MprisCmd::CycleLoop => {
            let next = match state.loop_status.as_str() {
                "None" => "Playlist",
                "Playlist" => "Track",
                _ => "None",
            };
            state.loop_status = next.to_string();
            set_player_prop(conn, &state.bus_name, "LoopStatus", Value::from(next));
        }
        MprisCmd::SetVolume(vol) => {
            state.volume = vol.clamp(0.0, 1.0);
            set_player_prop(conn, &state.bus_name, "Volume", Value::from(state.volume));
        }
        MprisCmd::AdjustVolume(delta) => {
            state.volume = (state.volume + delta).clamp(0.0, 1.0);
            set_player_prop(conn, &state.bus_name, "Volume", Value::from(state.volume));
        }
        MprisCmd::Refresh => {}
    }
}
