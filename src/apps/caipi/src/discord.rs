//! Discord Rich Presence (`CAIPI_DISCORD_APP_ID`): while the title runs, the
//! player's Discord shows it as played, with the time since it started, what
//! the player is doing (in what vehicle, with how many stars) and in which
//! part of the map ([`says`]).
//!
//! Off unless the variable names a Discord application (its numeric ID, from
//! the Discord developer portal; the application's name is what Discord shows
//! as played). `CAIPI_DISCORD_DETAILS` and `CAIPI_DISCORD_STATE` are the two
//! lines under it for as long as the player's state is not known (or always,
//! with `CAIPI_DISCORD_LIVE=0`), `CAIPI_DISCORD_IMAGE` the key of an art asset
//! of the application (or an https address) and `CAIPI_DISCORD_IMAGE_TEXT` its
//! tooltip.
//!
//! One thread of ours talks to the Discord client over its local pipe
//! (`\\.\pipe\discord-ipc-N`): the handshake, then every [`LOOK`] it answers
//! what Discord sent and, when what is shown changed, sends a `SET_ACTIVITY`,
//! no more often than Discord takes them ([`APART`]). Discord clears the
//! presence when our process ends and the pipe with it. With no Discord
//! running, or after it closes, the thread tries again every 20 s. Nothing
//! here touches a frame, and the title's memory is only read
//! (`caipi_hle::vehicle::status`).

use std::fs::File;
use std::io::{Read, Write};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use caipi_hle::vehicle::status::{self, Play, Ride, Status};

mod region;

const OP_HANDSHAKE: u32 = 0;
const OP_FRAME: u32 = 1;
const OP_CLOSE: u32 = 2;
const OP_PING: u32 = 3;
const OP_PONG: u32 = 4;

/// The longest message read from Discord; its answers are a few KB.
const LARGEST_MESSAGE: usize = 1 << 20;
/// How long to wait before looking for Discord again.
const RETRY: Duration = Duration::from_secs(20);
/// How often to look at Discord's messages and at the player.
const LOOK: Duration = Duration::from_secs(2);
/// The least time between two activities: Discord takes five in 20 s, and
/// drops a client's when they come faster for long.
const APART: Duration = Duration::from_secs(15);
/// Discord's limit on each text field of an activity, in characters.
const MOST_CHARS: usize = 128;

/// Starts the presence thread when `CAIPI_DISCORD_APP_ID` names an application.
pub fn start() {
    let Some(app_id) = std::env::var("CAIPI_DISCORD_APP_ID")
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
    else {
        return;
    };
    let started = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let given = Given {
        app_id,
        details: env_text("CAIPI_DISCORD_DETAILS"),
        state: env_text("CAIPI_DISCORD_STATE"),
        image: env_text("CAIPI_DISCORD_IMAGE"),
        image_text: env_text("CAIPI_DISCORD_IMAGE_TEXT"),
        live: std::env::var("CAIPI_DISCORD_LIVE").map_or(true, |v| v.trim() != "0"),
        started,
    };
    println!("discord        presence for application {}", given.app_id);
    let spawned = std::thread::Builder::new()
        .name("discord presence".into())
        .spawn(move || keep_presence(&given));
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "discord: no thread for the presence");
    }
}

/// What the environment gave.
struct Given {
    app_id: String,
    details: Option<String>,
    state: Option<String>,
    image: Option<String>,
    image_text: Option<String>,
    live: bool,
    started: u64,
}

impl Given {
    /// The activity to show with the player as in `now`.
    fn activity(&self, now: Option<Status>) -> String {
        let (details, state) = match now.filter(|_| self.live) {
            Some(now) => says(&now, self.details.as_deref()),
            None => (self.details.clone(), self.state.clone()),
        };
        activity_json(
            details.as_deref(),
            state.as_deref(),
            self.image.as_deref(),
            self.image_text.as_deref(),
            self.started,
        )
    }
}

/// The two lines for what the player is doing: what, and where. In the menu
/// the second is `mode`, the first the launcher gave.
fn says(now: &Status, mode: Option<&str>) -> (Option<String>, Option<String>) {
    let place = now.position.and_then(region::name).map(str::to_owned);
    let (what, place) = match now.play {
        Play::Menu => ("No menu principal".to_owned(), mode.map(str::to_owned)),
        Play::Paused => ("Jogo pausado".to_owned(), place),
        Play::Map => ("Olhando o mapa".to_owned(), place),
        Play::World if now.wanted > 0 => {
            (format!("Fugindo da polícia {} {}", by(now.ride), "★".repeat(now.wanted as usize)), place)
        }
        Play::World => (doing(now.ride).to_owned(), place),
    };
    (Some(what), place)
}

/// What a player with no stars does.
fn doing(ride: Option<(Ride, bool)>) -> &'static str {
    let Some((ride, drives)) = ride else { return "A pé" };
    match (ride, drives) {
        (Ride::Train, _) => "Viajando de trem",
        (Ride::Car, true) => "Dirigindo um carro",
        (Ride::Quad, true) => "Pilotando um quadriciclo",
        (Ride::Motorbike, true) => "Pilotando uma moto",
        (Ride::Bicycle, true) => "Andando de bicicleta",
        (Ride::Boat, true) => "Pilotando um barco",
        (Ride::Plane, true) => "Pilotando um avião",
        (Ride::Helicopter, true) => "Pilotando um helicóptero",
        (Ride::Blimp, true) => "Pilotando um dirigível",
        (Ride::Car, false) => "De carona em um carro",
        (Ride::Quad, false) => "De carona em um quadriciclo",
        (Ride::Motorbike, false) => "De carona em uma moto",
        (Ride::Bicycle, false) => "De carona em uma bicicleta",
        (Ride::Boat, false) => "De carona em um barco",
        (Ride::Plane, false) => "Passageiro de um avião",
        (Ride::Helicopter, false) => "Passageiro de um helicóptero",
        (Ride::Blimp, false) => "Passageiro de um dirigível",
    }
}

/// How a player with stars gets away.
fn by(ride: Option<(Ride, bool)>) -> &'static str {
    match ride.map(|(ride, _)| ride) {
        None => "a pé",
        Some(Ride::Car) => "de carro",
        Some(Ride::Quad) => "de quadriciclo",
        Some(Ride::Motorbike) => "de moto",
        Some(Ride::Bicycle) => "de bicicleta",
        Some(Ride::Boat) => "de barco",
        Some(Ride::Train) => "de trem",
        Some(Ride::Plane) => "de avião",
        Some(Ride::Helicopter) => "de helicóptero",
        Some(Ride::Blimp) => "de dirigível",
    }
}

/// The activity sent last, and when.
#[derive(Default)]
struct Sent {
    last: Option<(Instant, String)>,
    count: u64,
}

impl Sent {
    /// Whether `activity` is to be sent at `now`: it is another than the last,
    /// and that one was [`APART`] ago.
    fn due(&self, now: Instant, activity: &str) -> bool {
        self.last.as_ref().is_none_or(|(at, last)| last != activity && now.saturating_duration_since(*at) >= APART)
    }

    /// Notes `activity` as sent at `now`; gives its nonce.
    fn note(&mut self, now: Instant, activity: String) -> String {
        self.last = Some((now, activity));
        self.count += 1;
        format!("caipi-{}", self.count)
    }
}

/// A text variable, trimmed and cut to Discord's limit; `None` when unset or
/// shorter than Discord takes (two characters).
fn env_text(name: &str) -> Option<String> {
    let value = std::env::var(name).ok()?;
    let value: String = value.trim().chars().take(MOST_CHARS).collect();
    (value.chars().count() >= 2).then_some(value)
}

/// `text` as a JSON string, quotes included.
fn json_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The activity object of `SET_ACTIVITY`.
fn activity_json(
    details: Option<&str>,
    state: Option<&str>,
    image: Option<&str>,
    image_text: Option<&str>,
    started: u64,
) -> String {
    let mut fields = Vec::new();
    if let Some(details) = details {
        fields.push(format!("\"details\":{}", json_string(details)));
    }
    if let Some(state) = state {
        fields.push(format!("\"state\":{}", json_string(state)));
    }
    fields.push(format!("\"timestamps\":{{\"start\":{started}}}"));
    if let Some(image) = image {
        let mut assets = vec![format!("\"large_image\":{}", json_string(image))];
        if let Some(text) = image_text {
            assets.push(format!("\"large_text\":{}", json_string(text)));
        }
        fields.push(format!("\"assets\":{{{}}}", assets.join(",")));
    }
    fields.push("\"instance\":false".to_owned());
    format!("{{{}}}", fields.join(","))
}

/// Looks for Discord, shows the presence, and starts again when it closes.
fn keep_presence(given: &Given) {
    let mut told = false;
    loop {
        if let Some(mut pipe) = connect() {
            match session(&mut pipe, given) {
                Ok(()) => tracing::info!("discord: the client closed the presence pipe"),
                Err(e) if !told => {
                    told = true;
                    tracing::info!(error = %e, "discord: presence not shown (tried again every 20 s)");
                }
                Err(_) => {}
            }
        }
        std::thread::sleep(RETRY);
    }
}

/// The first of Discord's pipes that opens.
fn connect() -> Option<File> {
    (0..10).find_map(|n| {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(format!(r"\\.\pipe\discord-ipc-{n}"))
            .ok()
    })
}

fn session(pipe: &mut File, given: &Given) -> std::io::Result<()> {
    send(pipe, OP_HANDSHAKE, &format!("{{\"v\":1,\"client_id\":{}}}", json_string(&given.app_id)))?;
    let (op, body) = receive(pipe)?;
    if op == OP_CLOSE {
        return Err(std::io::Error::other(format!("handshake refused: {}", cut(&body))));
    }
    let pid = std::process::id();
    let mut sent = Sent::default();
    let mut answered = false;
    loop {
        // A read of an empty pipe would hold the writes back too.
        while waiting(pipe)? > 0 {
            let (op, body) = receive(pipe)?;
            match op {
                OP_PING => send(pipe, OP_PONG, &body)?,
                OP_CLOSE => return Ok(()),
                _ if body.contains("\"nonce\":\"caipi-") => {
                    if body.contains("\"evt\":\"ERROR\"") {
                        tracing::warn!(answer = %cut(&body), "discord: the presence was refused");
                    } else if !std::mem::replace(&mut answered, true) {
                        tracing::info!("discord: presence shown");
                    }
                }
                _ => {}
            }
        }
        let activity = given.activity(status::status());
        let now = Instant::now();
        if sent.due(now, &activity) {
            tracing::info!(%activity, "discord: shows");
            let message = format!("{{\"cmd\":\"SET_ACTIVITY\",\"args\":{{\"pid\":{pid},\"activity\":{activity}}}");
            let nonce = sent.note(now, activity);
            send(pipe, OP_FRAME, &format!("{message},\"nonce\":\"{nonce}\"}}"))?;
        }
        std::thread::sleep(LOOK);
    }
}

/// How many bytes Discord sent that were not read yet; an error once it
/// closed the pipe.
#[cfg(windows)]
fn waiting(pipe: &File) -> std::io::Result<u32> {
    use std::os::windows::io::AsRawHandle;
    use std::ptr::null_mut;
    let mut there = 0;
    // SAFETY: a pipe's handle that `pipe` keeps open; only the count is asked.
    let ok = unsafe {
        windows_sys::Win32::System::Pipes::PeekNamedPipe(
            pipe.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            &mut there,
            null_mut(),
        )
    };
    if ok == 0 { Err(std::io::Error::last_os_error()) } else { Ok(there) }
}

#[cfg(not(windows))]
fn waiting(_pipe: &File) -> std::io::Result<u32> {
    Ok(0)
}

/// A message's start, for a log line.
fn cut(body: &str) -> String {
    body.chars().take(300).collect()
}

fn send(pipe: &mut File, op: u32, body: &str) -> std::io::Result<()> {
    let mut message = Vec::with_capacity(8 + body.len());
    message.extend_from_slice(&op.to_le_bytes());
    message.extend_from_slice(&u32::try_from(body.len()).unwrap_or(u32::MAX).to_le_bytes());
    message.extend_from_slice(body.as_bytes());
    pipe.write_all(&message)?;
    pipe.flush()
}

fn receive(pipe: &mut File) -> std::io::Result<(u32, String)> {
    let mut header = [0u8; 8];
    pipe.read_exact(&mut header)?;
    let op = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
    let len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
    if len > LARGEST_MESSAGE {
        return Err(std::io::Error::other(format!("a {len}-byte message")));
    }
    let mut body = vec![0u8; len];
    pipe.read_exact(&mut body)?;
    Ok((op, String::from_utf8_lossy(&body).into_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_are_escaped_for_json() {
        assert_eq!(json_string(r#"a "b" \ c"#), r#""a \"b\" \\ c""#);
        assert_eq!(json_string("x\ny"), r#""x\ny""#);
        assert_eq!(json_string("Modo Série S"), "\"Modo Série S\"");
    }

    #[test]
    fn the_activity_has_only_the_fields_given() {
        assert_eq!(
            activity_json(Some("Modo Livre"), None, None, None, 7),
            r#"{"details":"Modo Livre","timestamps":{"start":7},"instance":false}"#
        );
        assert_eq!(
            activity_json(Some("d"), Some("s"), Some("logo"), Some("Title"), 1),
            r#"{"details":"d","state":"s","timestamps":{"start":1},"assets":{"large_image":"logo","large_text":"Title"},"instance":false}"#
        );
    }

    const BEACH: Option<[f32; 3]> = Some([1740.5, -226.9, 8.9]);

    fn lines(play: Play, ride: Option<(Ride, bool)>, wanted: u32, position: Option<[f32; 3]>) -> String {
        let (what, place) = says(&Status { play, ride, wanted, position }, Some("Modo PS5 Pro"));
        format!("{} | {}", what.unwrap(), place.unwrap_or_default())
    }

    #[test]
    fn the_lines_say_what_and_where() {
        assert_eq!(lines(Play::Menu, None, 0, None), "No menu principal | Modo PS5 Pro");
        assert_eq!(lines(Play::World, None, 0, BEACH), "A pé | Praia");
        assert_eq!(lines(Play::World, Some((Ride::Car, true)), 0, BEACH), "Dirigindo um carro | Praia");
        assert_eq!(lines(Play::World, Some((Ride::Motorbike, false)), 0, None), "De carona em uma moto | ");
        assert_eq!(lines(Play::World, Some((Ride::Car, true)), 3, BEACH), "Fugindo da polícia de carro ★★★ | Praia");
        assert_eq!(lines(Play::World, None, 1, BEACH), "Fugindo da polícia a pé ★ | Praia");
        assert_eq!(lines(Play::Paused, None, 2, BEACH), "Jogo pausado | Praia");
        assert_eq!(lines(Play::Map, None, 0, BEACH), "Olhando o mapa | Praia");
    }

    #[test]
    fn the_given_lines_stay_while_nothing_is_known() {
        let mut given = Given {
            app_id: "1".into(),
            details: Some("Modo PS5 Pro".into()),
            state: Some("Jogando no PC".into()),
            image: None,
            image_text: None,
            live: true,
            started: 7,
        };
        let fixed = r#"{"details":"Modo PS5 Pro","state":"Jogando no PC","timestamps":{"start":7},"instance":false}"#;
        assert_eq!(given.activity(None), fixed);
        let walking = Status { play: Play::World, ride: None, wanted: 0, position: BEACH };
        assert_eq!(
            given.activity(Some(walking)),
            r#"{"details":"A pé","state":"Praia","timestamps":{"start":7},"instance":false}"#
        );
        given.live = false;
        assert_eq!(given.activity(Some(walking)), fixed);
    }

    #[test]
    fn a_change_is_sent_once_and_not_too_soon() {
        let start = Instant::now();
        let mut sent = Sent::default();
        assert!(sent.due(start, "a"));
        assert_eq!(sent.note(start, "a".into()), "caipi-1");
        assert!(!sent.due(start + APART, "a"), "nothing changed");
        assert!(!sent.due(start + APART / 2, "b"), "too soon");
        assert!(sent.due(start + APART, "b"));
        assert_eq!(sent.note(start + APART, "b".into()), "caipi-2");
    }

    #[test]
    #[cfg(windows)]
    fn a_discord_gets_the_handshake_and_the_activity() {
        use std::os::windows::io::FromRawHandle;
        use windows_sys::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW};
        let name = format!(r"\\.\pipe\caipi-test-discord-{}", std::process::id());
        let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
        // SAFETY: a name with its end; duplex, blocking, bytes, one instance.
        let mut server = unsafe {
            let pipe = CreateNamedPipeW(wide.as_ptr(), 3, 0, 1, 4096, 4096, 0, std::ptr::null());
            File::from_raw_handle(pipe)
        };
        let given = Given {
            app_id: "42".into(),
            details: Some("Modo PS5 Pro".into()),
            state: None,
            image: None,
            image_text: None,
            live: true,
            started: 7,
        };
        let client = std::thread::spawn(move || {
            let mut pipe = std::fs::OpenOptions::new().read(true).write(true).open(name).unwrap();
            session(&mut pipe, &given)
        });
        use std::os::windows::io::AsRawHandle;
        // SAFETY: the pipe made above.
        unsafe { ConnectNamedPipe(server.as_raw_handle(), std::ptr::null_mut()) };
        assert_eq!(receive(&mut server).unwrap(), (OP_HANDSHAKE, r#"{"v":1,"client_id":"42"}"#.to_owned()));
        send(&mut server, OP_FRAME, r#"{"evt":"READY"}"#).unwrap();
        let (op, body) = receive(&mut server).unwrap();
        let pid = std::process::id();
        assert_eq!(op, OP_FRAME);
        assert_eq!(
            body,
            format!(
                r#"{{"cmd":"SET_ACTIVITY","args":{{"pid":{pid},"activity":{{"details":"Modo PS5 Pro","timestamps":{{"start":7}},"instance":false}}}},"nonce":"caipi-1"}}"#
            )
        );
        send(&mut server, OP_PING, "still there").unwrap();
        assert_eq!(receive(&mut server).unwrap(), (OP_PONG, "still there".to_owned()));
        send(&mut server, OP_CLOSE, "{}").unwrap();
        assert!(client.join().unwrap().is_ok());
    }
}
