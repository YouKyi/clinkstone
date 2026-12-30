//! A sequence of voice server orders on a real MLS session. The authentic messages
//! come from the fake Discord's authority, the input chooses the order and the altered bytes.
use fake_discord::{Authority, proposals, split_commit};
use std::sync::LazyLock;
use voice::fuzz::Mls;

const BOT: u64 = 2;
const GUEST: u64 = 3;

struct Fixed {
    sender: Vec<u8>,
    add: Vec<u8>,
    change: Vec<u8>,
    remove: Vec<u8>,
}
static FIXED: LazyLock<Fixed> = LazyLock::new(|| {
    const ERROR: &str = "message MLS";
    let authority = Authority::new(1).expect(ERROR);
    let mut guest = authority.member(GUEST).expect(ERROR);
    let package = guest.create_key_package().expect(ERROR);
    let list = |item| proposals(false, &[item]).expect(ERROR);
    Fixed {
        sender: authority.external_sender().expect(ERROR),
        add: list(authority.add(0, GUEST, &package).expect(ERROR)),
        change: list(authority.change_extensions(0).expect(ERROR)),
        remove: list(authority.remove(1, 1).expect(ERROR)),
    }
});

fn take<const N: usize>(data: &mut &[u8]) -> Option<[u8; N]> {
    let (head, rest) = data.split_first_chunk()?;
    *data = rest;
    Some(*head)
}

pub fn run(mut data: &[u8]) {
    let mut mls = Mls::new(BOT, 1);
    mls.member(GUEST, true);
    let mut commit = Vec::new();
    let mut welcome = Vec::new();
    for _ in 0..24 {
        let Some([order, a]) = take(&mut data) else {
            return;
        };
        let id = u16::from(a);
        let (op, mut body) = match order % 12 {
            0 => (4, vec![]),
            1 => (21, vec![]),
            2 => (22, vec![]),
            3 => (24, vec![]),
            4 => {
                mls.member(u64::from(a), a & 1 == 0);
                continue;
            }
            5 => (25, FIXED.sender.clone()),
            6 => (27, FIXED.add.clone()),
            7 => (27, FIXED.change.clone()),
            8 => (27, FIXED.remove.clone()),
            9 => (29, [&id.to_be_bytes(), &*commit].concat()),
            10 => (30, [&id.to_be_bytes(), &*welcome].concat()),
            _ => {
                let Some(size) = take(&mut data) else { return };
                let n = usize::from(u16::from_be_bytes(size)).min(data.len());
                let (body, rest) = data.split_at(n);
                data = rest;
                ([25, 27, 29, 30][usize::from(a & 3)], body.to_vec())
            }
        };
        // Up to fifteen altered bytes, then a possible cut.
        for _ in 0..order >> 4 {
            let Some([hi, lo, mask]) = take(&mut data) else {
                break;
            };
            let at = usize::from(u16::from_be_bytes([hi, lo]));
            match body.len() {
                0 => {}
                _ if mask == 0 => body.truncate(at),
                n => body[at % n] ^= mask,
            }
        }
        let Some(messages) = mls.step(op, id, u16::from(a & 1), body) else {
            return;
        };
        for message in messages {
            if let Some(body) = message.strip_prefix(&[28]) {
                match split_commit(body) {
                    Ok((c, w)) => (commit, welcome) = (c.to_vec(), w.to_vec()),
                    Err(_) => commit = body.to_vec(),
                }
            }
        }
    }
}
