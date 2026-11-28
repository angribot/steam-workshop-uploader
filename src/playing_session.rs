use std::{
    collections::HashSet,
    hash::{BuildHasher, Hasher, RandomState},
    net::{IpAddr, Ipv4Addr, UdpSocket},
    time::{Duration, Instant},
};

const DISCOVERY_PORT: u16 = 27036;
const REPLY_WINDOW: Duration = Duration::from_millis(1500);
const PACKET_MAGIC: [u8; 8] = [0xff, 0xff, 0xff, 0xff, 0x21, 0x4c, 0x5f, 0xa0];
const MSG_DISCOVERY: u64 = 0;
const MSG_STATUS: u64 = 1;
// Field numbers of Steam's remote client broadcast messages, from SteamDatabase/Protobufs
// steam/steammessages_remoteclient_discovery.proto.
const HEADER_CLIENT_ID: u64 = 1;
const HEADER_MSG_TYPE: u64 = 2;
const DISCOVERY_SEQ_NUM: u64 = 1;
const STATUS_HOSTNAME: u64 = 4;
const STATUS_USERS: u64 = 9;
const STATUS_GAMES_RUNNING: u64 = 14;
const USER_STEAMID: u64 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
struct ClientStatus {
    hostname: String,
    games_running: bool,
    steam_ids: Vec<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Reply {
    address: IpAddr,
    status: ClientStatus,
}

pub fn ensure_account_not_playing_elsewhere() -> Result<(), String> {
    let interfaces = if_addrs::get_if_addrs()
        .map_err(|error| format!("could not list network interfaces: {error}"))?;
    let local_addresses = interfaces.iter().map(|interface| interface.ip()).collect();
    let broadcast_addresses = interfaces
        .iter()
        .filter(|interface| !interface.is_loopback())
        .filter_map(|interface| match &interface.addr {
            if_addrs::IfAddr::V4(address) => address.broadcast,
            if_addrs::IfAddr::V6(_) => None,
        })
        .collect::<HashSet<_>>();

    let replies = discover(&broadcast_addresses)
        .map_err(|error| format!("Steam LAN discovery failed: {error}"))?;
    find_conflict(&local_addresses, &replies)
}

fn discover(broadcast_addresses: &HashSet<Ipv4Addr>) -> std::io::Result<Vec<Reply>> {
    let socket = UdpSocket::bind("0.0.0.0:0")?;
    socket.set_broadcast(true)?;
    socket.set_read_timeout(Some(Duration::from_millis(100)))?;

    let packet = discovery_packet(RandomState::new().build_hasher().finish());
    for address in broadcast_addresses {
        socket.send_to(&packet, (*address, DISCOVERY_PORT))?;
    }

    let mut replies = Vec::new();
    let mut seen = HashSet::new();
    let mut buffer = [0; 2048];
    let deadline = Instant::now() + REPLY_WINDOW;
    while Instant::now() < deadline {
        let (length, source) = match socket.recv_from(&mut buffer) {
            Ok(received) => received,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                continue;
            }
            Err(error) => return Err(error),
        };
        if let Some(status) = parse_status(&buffer[..length])
            && seen.insert(source)
        {
            replies.push(Reply {
                address: source.ip(),
                status,
            });
        }
    }
    Ok(replies)
}

fn find_conflict(local_addresses: &HashSet<IpAddr>, replies: &[Reply]) -> Result<(), String> {
    let account_ids = replies
        .iter()
        .filter(|reply| local_addresses.contains(&reply.address))
        .flat_map(|reply| reply.status.steam_ids.iter().copied())
        .collect::<HashSet<_>>();
    if account_ids.is_empty() {
        return Err(format!(
            "the local Steam client did not report a signed-in account to LAN discovery \
             (UDP {DISCOVERY_PORT}); cannot verify that the account is not playing on \
             another computer, so Steam was not touched"
        ));
    }

    match replies.iter().find(|reply| {
        !local_addresses.contains(&reply.address)
            && reply.status.games_running
            && reply
                .status
                .steam_ids
                .iter()
                .any(|steam_id| account_ids.contains(steam_id))
    }) {
        Some(reply) => Err(format!(
            "this Steam account is running a game on {} ({}); uploading now would sign \
             this computer out of Steam, so nothing was uploaded",
            reply.status.hostname, reply.address
        )),
        None => Ok(()),
    }
}

fn discovery_packet(client_id: u64) -> Vec<u8> {
    let mut header = Vec::new();
    write_varint_field(&mut header, HEADER_CLIENT_ID, client_id);
    write_varint_field(&mut header, HEADER_MSG_TYPE, MSG_DISCOVERY);
    let mut body = Vec::new();
    write_varint_field(&mut body, DISCOVERY_SEQ_NUM, 1);

    let mut packet = PACKET_MAGIC.to_vec();
    for section in [header, body] {
        packet.extend_from_slice(&(section.len() as u32).to_le_bytes());
        packet.extend_from_slice(&section);
    }
    packet
}

fn parse_status(packet: &[u8]) -> Option<ClientStatus> {
    let rest = packet.strip_prefix(&PACKET_MAGIC)?;
    let (header, rest) = length_prefixed(rest)?;
    let (body, _) = length_prefixed(rest)?;

    let mut message_type = MSG_DISCOVERY;
    for field in Fields(header) {
        if let (HEADER_MSG_TYPE, Value::Varint(value)) = field? {
            message_type = value;
        }
    }
    if message_type != MSG_STATUS {
        return None;
    }

    let mut status = ClientStatus {
        hostname: String::new(),
        games_running: false,
        steam_ids: Vec::new(),
    };
    for field in Fields(body) {
        match field? {
            (STATUS_HOSTNAME, Value::Bytes(hostname)) => {
                status.hostname = String::from_utf8_lossy(hostname).into_owned();
            }
            (STATUS_USERS, Value::Bytes(user)) => {
                for user_field in Fields(user) {
                    if let (USER_STEAMID, Value::Fixed64(steam_id)) = user_field? {
                        status.steam_ids.push(steam_id);
                    }
                }
            }
            (STATUS_GAMES_RUNNING, Value::Varint(games_running)) => {
                status.games_running = games_running != 0;
            }
            _ => {}
        }
    }
    Some(status)
}

fn length_prefixed(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let (length, rest) = bytes.split_first_chunk::<4>()?;
    let length = usize::try_from(u32::from_le_bytes(*length)).ok()?;
    (rest.len() >= length).then(|| rest.split_at(length))
}

fn write_varint_field(out: &mut Vec<u8>, number: u64, value: u64) {
    write_varint(out, number << 3);
    write_varint(out, value);
}

fn write_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

enum Value<'a> {
    Varint(u64),
    Fixed64(u64),
    Bytes(&'a [u8]),
    Fixed32,
}

struct Fields<'a>(&'a [u8]);

impl<'a> Fields<'a> {
    fn varint(&mut self) -> Option<u64> {
        let mut value = 0;
        for shift in (0..64).step_by(7) {
            let (&byte, rest) = self.0.split_first()?;
            self.0 = rest;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Some(value);
            }
        }
        None
    }

    fn take(&mut self, length: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(length)?;
        self.0 = rest;
        Some(taken)
    }

    fn field(&mut self) -> Option<(u64, Value<'a>)> {
        let key = self.varint()?;
        let value = match key & 7 {
            0 => Value::Varint(self.varint()?),
            1 => Value::Fixed64(u64::from_le_bytes(self.take(8)?.try_into().ok()?)),
            2 => {
                let length = usize::try_from(self.varint()?).ok()?;
                Value::Bytes(self.take(length)?)
            }
            5 => {
                self.take(4)?;
                Value::Fixed32
            }
            _ => return None,
        };
        Some((key >> 3, value))
    }
}

impl<'a> Iterator for Fields<'a> {
    type Item = Option<(u64, Value<'a>)>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.0.is_empty() {
            return None;
        }
        let field = self.field();
        if field.is_none() {
            self.0 = &[];
        }
        Some(field)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACCOUNT: u64 = 76561197960265729;
    const OTHER_ACCOUNT: u64 = 76561197960265730;

    fn varint(mut value: u64, out: &mut Vec<u8>) {
        loop {
            let byte = (value & 0x7f) as u8;
            value >>= 7;
            if value == 0 {
                out.push(byte);
                return;
            }
            out.push(byte | 0x80);
        }
    }

    fn status_packet(hostname: &str, games_running: bool, steam_ids: &[u64]) -> Vec<u8> {
        let mut header = vec![0x08];
        varint(42, &mut header);
        header.push(0x10);
        varint(MSG_STATUS, &mut header);

        let mut body = vec![0x08];
        varint(8, &mut body);
        body.push(0x22);
        varint(hostname.len() as u64, &mut body);
        body.extend_from_slice(hostname.as_bytes());
        for steam_id in steam_ids {
            body.extend_from_slice(&[0x4a, 9, 0x09]);
            body.extend_from_slice(&steam_id.to_le_bytes());
        }
        body.extend_from_slice(&[0x70, u8::from(games_running)]);
        body.extend_from_slice(&[0x7a, 0x02, b'0', b'0']);

        let mut packet = PACKET_MAGIC.to_vec();
        packet.extend_from_slice(&(header.len() as u32).to_le_bytes());
        packet.extend_from_slice(&header);
        packet.extend_from_slice(&(body.len() as u32).to_le_bytes());
        packet.extend_from_slice(&body);
        packet
    }

    fn reply(address: &str, games_running: bool, steam_ids: &[u64]) -> Reply {
        Reply {
            address: address.parse().unwrap(),
            status: ClientStatus {
                hostname: format!("host-{address}"),
                games_running,
                steam_ids: steam_ids.to_vec(),
            },
        }
    }

    fn local() -> HashSet<IpAddr> {
        HashSet::from(["10.0.0.2".parse().unwrap()])
    }

    #[test]
    fn parses_status_packet() {
        assert_eq!(
            parse_status(&status_packet("DESKTOP", true, &[ACCOUNT])),
            Some(ClientStatus {
                hostname: "DESKTOP".to_owned(),
                games_running: true,
                steam_ids: vec![ACCOUNT],
            })
        );
    }

    #[test]
    fn ignores_non_status_packets() {
        let mut packet = status_packet("DESKTOP", true, &[ACCOUNT]);
        packet[15] = MSG_DISCOVERY as u8;
        assert_eq!(parse_status(&packet), None);
        assert_eq!(parse_status(b"not a steam packet"), None);
    }

    #[test]
    fn rejects_same_account_playing_on_another_host() {
        let replies = [
            reply("10.0.0.2", false, &[ACCOUNT]),
            reply("10.0.0.3", true, &[ACCOUNT]),
        ];
        let error = find_conflict(&local(), &replies).unwrap_err();
        assert!(error.contains("host-10.0.0.3"), "{error}");
    }

    #[test]
    fn allows_idle_hosts_other_accounts_and_local_games() {
        let replies = [
            reply("10.0.0.2", true, &[ACCOUNT]),
            reply("10.0.0.3", false, &[ACCOUNT]),
            reply("10.0.0.4", true, &[OTHER_ACCOUNT]),
        ];
        assert_eq!(find_conflict(&local(), &replies), Ok(()));
    }

    #[test]
    fn rejects_when_local_steam_does_not_answer() {
        let replies = [reply("10.0.0.3", false, &[ACCOUNT])];
        assert!(find_conflict(&local(), &replies).is_err());
    }

    #[test]
    fn rejects_when_local_steam_has_no_signed_in_account() {
        let replies = [reply("10.0.0.2", false, &[])];
        assert!(find_conflict(&local(), &replies).is_err());
    }
}
