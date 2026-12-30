use super::*;
use davey::ProposalsOperationType;

const GUEST: u64 = 555555555555555555;
const NEXT: u64 = 666666666666666666;

#[tokio::test]
#[ignore = "crates/voice/check, one vCPU"]
async fn burst() -> Result<()> {
    play_case(&burst_dave, true).await?;
    Ok(())
}

async fn burst_dave() -> Result<()> {
    use futures_util::{StreamExt, TryStreamExt, future::try_join_all, stream};

    const VOICES: usize = 500;
    // Prepare the sockets before releasing the 500 op 4 simultaneously.
    let waiting = stream::iter(0..VOICES)
        .map(|_| async {
            let mut cfg = config()?;
            cfg.edit = Arc::new(|_, v| {
                if v["op"] == 8 {
                    v["d"]["heartbeat_interval"] = json!(30_000);
                }
                (v["op"] != 4).then_some(Duration::ZERO)
            });
            let mut c = Case::start(cfg).await?;
            c.patch(json!({"voice":c.voice})).await?;
            let mut p = c.server.peer().await?;
            p.wait(1).await?;
            Ok::<_, anyhow::Error>((c, p))
        })
        .buffer_unordered(32)
        .try_collect::<Vec<_>>()
        .await?;
    let start = std::time::Instant::now();
    let groups = try_join_all(waiting.into_iter().map(|(c, mut p)| async move {
        p.json(description(AES, p.key, 1)).await?;
        let t = p.transport().await?;
        let member = Authority::new(CHANNEL)?
            .prepare(&mut p, BOT, MEMBER, Creator::Bot, 1, true)
            .await?;
        Ok::<_, anyhow::Error>((c, p, t, member))
    }))
    .await?;
    try_join_all(
        groups
            .into_iter()
            .map(|(c, mut p, mut t, mut m)| async move {
                let _track = c.play(10, None).await?;
                p.execute(1).await?;
                let mut cur = 0;
                markers(&c.log, &mut cur, &mut t, Some(&mut m), 0..10).await?;
                silence(&c.log, &mut cur, &mut t).await?;
                ensure!(c.get().await?["state"]["connected"] == true, "voice closed");
                c.delete().await
            }),
    )
    .await?;
    eprintln!(
        "{VOICES} DAVE voices, ten markers decrypted and five silences each in {:?}",
        start.elapsed()
    );
    Ok(())
}

async fn start() -> Result<(Case, Peer, Transport, Authority)> {
    let mut cfg = config()?;
    cfg.dave = 1;
    let mut c = Case::start(cfg).await?;
    let (p, t) = c.connect().await?;
    Ok((c, p, t, Authority::new(CHANNEL)?))
}
async fn announce(p: &Peer, ids: &[u64]) -> Result<()> {
    p.json(json!({"op":11,"d":{"user_ids":ids.iter().map(u64::to_string).collect::<Vec<_>>()}}))
        .await
}
fn add(a: &Authority, epoch: u64, user: u64) -> Result<Vec<u8>> {
    a.add(epoch, user, &a.member(user)?.create_key_package()?)
}

async fn propose(p: &mut Peer, batch: &[u8]) -> Result<Vec<u8>> {
    p.binary(6, 27, batch).await?;
    let msg = p.wait(28).await?;
    Ok(split_commit(&msg.bytes[1..])?.0.to_vec())
}

async fn refused(p: &mut Peer, id: u16) -> Result<()> {
    let v = p.wait(31).await?.json().context("op 31")?;
    ensure!(v["d"]["transition_id"] == id, "op 31 number");
    Ok(())
}

// An op 15 serves as a bound to check that a message produced no response.
async fn answers(p: &mut Peer, at: usize) -> Result<Vec<u8>> {
    p.json(json!({"op":13,"d":{"user_id":"42"}})).await?;
    p.wait(15).await?;
    Ok(p.journal
        .since(at)?
        .iter()
        .filter(|e| !e.sent && e.channel == Channel::Voice(p.id))
        .filter_map(Entry::op)
        .filter(|op| *op >= 21)
        .collect())
}

async fn welcome(a: &Authority, p: &mut Peer, user: u64) -> Result<(Member, Vec<u8>)> {
    let k = p.wait(26).await?;
    let mut m = a.member(user)?;
    let prop = proposals(false, &[a.add(0, BOT, &k.bytes[1..])?])?;
    let result = m
        .process_proposals(
            ProposalsOperationType::APPEND,
            &prop[1..],
            Some(&[BOT, user]),
        )?
        .context("member commit")?;
    ensure!(m.process_commit(&result.commit)?, "commit ignored");
    Ok((Member::joined(m, BOT)?, result.welcome.context("welcome")?))
}

compare!(s25, external_sender);
async fn external_sender() -> Result<()> {
    let mut cfg = config()?;
    cfg.dave = 1;
    cfg.edit = Arc::new(|_, v| {
        Some(if v["op"] == 4 {
            350 * MS
        } else {
            Duration::ZERO
        })
    });
    let mut c = Case::start(cfg).await?;
    c.patch(json!({"voice":c.voice})).await?;
    let mut p = c.server.peer().await?;
    let first = Authority::new(CHANNEL)?;
    let second = Authority::new(CHANNEL)?;
    p.wait(1).await?;
    p.binary(1, 25, &first.external_sender()?).await?;
    let mut t = p.transport().await?;
    let (mut m, w) = welcome(&first, &mut p, MEMBER).await?;
    announce(&p, &[MEMBER, GUEST]).await?;
    p.transition(2, 30, 7, &w).await?;
    p.execute(7).await?;
    let _track = c.play(120, None).await?;
    let mut cursor = 0;
    markers(&c.log, &mut cursor, &mut t, Some(&mut m), 0..6).await?;
    p.binary(3, 25, &first.external_sender()?).await?;
    p.binary(4, 25, &second.external_sender()?).await?;
    propose(&mut p, &proposals(false, &[add(&first, 1, GUEST)?])?).await?;
    markers(&c.log, &mut cursor, &mut t, Some(&mut m), 6..12).await?;
    c.patch(json!({"paused":true})).await?;
    let next = paused(&c.log, &mut cursor, &mut t, Some(&mut m), 12).await?;
    p.close(Some(4006), "").await?;
    let mut n = c.server.peer().await?;
    n.wait(0).await?;
    n.wait(1).await?;
    n.binary(1, 25, &second.external_sender()?).await?;
    let new = n.transport().await?;
    let (mut other, w) = welcome(&second, &mut n, MEMBER).await?;
    n.transition(2, 30, 8, &w).await?;
    if rust() {
        n.execute(8).await?;
        t.ready(SSRC);
        t.rekey(&new.mode, n.key)?;
        c.patch(json!({"paused":false})).await?;
        markers(
            &c.log,
            &mut cursor,
            &mut t,
            Some(&mut other),
            next..next + 10,
        )
        .await?;
    } else {
        // DAVE-053. After 4006, the old sender remains associated with the group.
        refused(&mut n, 8).await?;
        n.wait(26).await?;
    }
    c.delete().await
}

compare!(s28, rejected_commits);
async fn rejected_commits() -> Result<()> {
    for fault in 0..4 {
        let (c, mut p, _, a) = start().await?;
        p.wait(26).await?;
        p.binary(1, 25, &a.external_sender()?).await?;
        announce(&p, &[MEMBER]).await?;
        let batch = proposals(false, &[add(&a, 0, MEMBER)?])?;
        if fault == 3 {
            let mut other = a.member(BOT)?;
            let commit = other
                .process_proposals(
                    ProposalsOperationType::APPEND,
                    &batch[1..],
                    Some(&[BOT, MEMBER]),
                )?
                .context("commit")?
                .commit;
            let at = c.log.mark();
            p.transition(3, 29, 8, &commit).await?;
            let reply = answers(&mut p, at).await?;
            ensure!(reply.is_empty(), "early commit {reply:?}");
        }
        let mut commit = propose(&mut p, &batch).await?;
        if fault == 3 {
            p.transition(4, 29, 9, &commit).await?;
            p.execute(9).await?;
        } else {
            ensure!(commit.len() > 21 && commit[4] == 8, "eight-byte group");
            match fault {
                0 => *commit.last_mut().context("commit")? ^= 1,
                1 => commit[20] ^= 1,
                _ => commit[12] ^= 1,
            }
            p.transition(4, 29, 9, &commit).await?;
            refused(&mut p, 9).await?;
            p.wait(26).await?;
            renewed_keys(&c.log, true)?;
        }
        c.delete().await?;
    }
    for duplicate in [false, true] {
        let (c, mut p, mut t, a) = start().await?;
        p.binary(1, 25, &a.external_sender()?).await?;
        announce(&p, &[MEMBER]).await?;
        let (mut m, mut w) = welcome(&a, &mut p, MEMBER).await?;
        let _track = c.play(100, None).await?;
        let mut cur = 0;
        if duplicate {
            p.transition(2, 30, 1, &w).await?;
            p.execute(1).await?;
            markers(&c.log, &mut cur, &mut t, Some(&mut m), 0..10).await?;
        } else {
            *w.last_mut().context("welcome")? ^= 1;
        }
        p.transition(3, 30, 2, &w).await?;
        refused(&mut p, 2).await?;
        let k = p.wait(26).await?;
        if duplicate && !rust() {
            ensure!(k.bytes.len() == 1, "DAVE-046, empty KeyPackage expected");
        } else {
            validate_package(BOT, &k.bytes[1..])?;
        }
        if duplicate {
            markers(&c.log, &mut cur, &mut t, Some(&mut m), 10..25).await?;
        } else {
            renewed_keys(&c.log, false)?;
        }
        c.delete().await?;
    }
    Ok(())
}

compare!(s29, batches);
async fn batches() -> Result<()> {
    let (c, mut p, _, a) = start().await?;
    p.wait(26).await?;
    p.binary(1, 25, &a.external_sender()?).await?;
    announce(&p, &[MEMBER, GUEST]).await?;
    let first = add(&a, 0, MEMBER)?;
    let unknown = add(&a, 0, NEXT)?;
    for (i, batch) in [
        proposals(false, std::slice::from_ref(&unknown))?,
        proposals(false, &[add(&a, 5, MEMBER)?])?,
        proposals(false, &[a.change_extensions(0)?])?,
        proposals(false, &[first.clone(), unknown])?,
        proposals(true, &[proposal_reference(&first)?])?,
        proposals(true, &[vec![1; 32]])?,
        proposals(false, &[])?,
    ]
    .iter()
    .enumerate()
    {
        let at = c.log.mark();
        p.binary(2, 27, batch).await?;
        let reply = answers(&mut p, at).await?;
        // DAVE-070/071. The reference keeps the first add of the mixed batch,
        // then produces an empty commit once all the proposals are removed.
        ensure!(
            if !rust() && matches!(i, 4 | 6) {
                reply == [28]
            } else {
                reply.is_empty()
            },
            "op 27 case {i}, responses {reply:?}"
        );
    }
    let valid = add(&a, 0, GUEST)?;
    propose(&mut p, &proposals(false, std::slice::from_ref(&valid))?).await?;
    p.binary(4, 25, &a.external_sender()?).await?;
    let at = c.log.mark();
    p.binary(5, 27, &proposals(true, &[proposal_reference(&valid)?])?)
        .await?;
    let reply = answers(&mut p, at).await?;
    ensure!(
        if rust() {
            reply.is_empty()
        } else {
            reply == [28]
        },
        "complete revocation {reply:?}"
    );
    c.delete().await
}

compare!(s30, incomplete);
async fn incomplete() -> Result<()> {
    for partial in [false, true] {
        let (c, mut p, mut t, a) = start().await?;
        let mut m = a
            .prepare(&mut p, BOT, MEMBER, Creator::Bot, 6, true)
            .await?;
        p.execute(6).await?;
        let _track = c.play(200, None).await?;
        let mut cur = 0;
        markers(&c.log, &mut cur, &mut t, Some(&mut m), 0..10).await?;
        announce(&p, &[GUEST, NEXT]).await?;
        let first = proposals(false, &[add(&a, 1, GUEST)?])?;
        let mut commit = propose(&mut p, &first).await?;
        if partial {
            commit = m
                .session
                .process_proposals(
                    ProposalsOperationType::APPEND,
                    &first[1..],
                    Some(&[BOT, MEMBER, GUEST]),
                )?
                .context("member commit")?
                .commit;
        }
        let second = propose(&mut p, &proposals(false, &[add(&a, 1, NEXT)?])?).await?;
        ensure!(commit != second, "two distinct commits");
        let at = c.log.mark();
        p.transition(7, 29, 9, &commit).await?;
        if rust() {
            // DAVE-072/073. The rejected commit must not interrupt the audio.
            refused(&mut p, 9).await?;
            let mut replacement = a
                .prepare(&mut p, BOT, MEMBER, Creator::Member, 10, true)
                .await?;
            markers(&c.log, &mut cur, &mut t, Some(&mut m), 10..20).await?;
            p.execute(10).await?;
            let mut switched = false;
            for expected in 20..50 {
                let mut packet = packet(&c.log, &mut cur, &mut t).await?;
                if !switched && packet.opus.get(packet.opus.len().saturating_sub(4)) == Some(&1) {
                    switched = true;
                }
                if switched {
                    replacement.decrypt(&mut packet)?;
                } else {
                    m.decrypt(&mut packet)?;
                }
                ensure!(position(&packet.opus)? == expected, "order on MLS resume");
            }
            ensure!(switched, "new group missing");
        } else {
            let reply = answers(&mut p, at).await?;
            ensure!(
                reply == [23],
                "Java response to the commit partial={partial} {reply:?}"
            );
        }
        c.delete().await?;
    }
    Ok(())
}

compare!(s32, departure);
async fn departure() -> Result<()> {
    let (mut c, mut p, mut t, a) = start().await?;
    let mut m = a
        .prepare(&mut p, BOT, MEMBER, Creator::Bot, 6, true)
        .await?;
    p.execute(6).await?;
    announce(&p, &[GUEST]).await?;
    advance(&mut p, &mut m, &proposals(false, &[add(&a, 1, GUEST)?])?, 7).await?;
    p.execute(7).await?;
    let leaf = m
        .session
        .group()
        .context("group")?
        .members()
        .find(|m| m.credential.serialized_content() == GUEST.to_be_bytes())
        .context("guest")?
        .index
        .u32();
    p.json(json!({"op":13,"d":{"user_id":GUEST.to_string()}}))
        .await?;
    p.wait(15).await?;
    advance(&mut p, &mut m, &proposals(false, &[a.remove(2, leaf)?])?, 8).await?;
    p.execute(8).await?;
    // Sending op 22 does not confirm its execution. Otherwise the very first
    // marker may still carry counter 1 of the group from before the removal.
    let at = c.log.mark();
    ensure!(
        answers(&mut p, at).await?.is_empty(),
        "response after op 22"
    );
    let _track = c.play(25, None).await?;
    let mut cur = 0;
    markers(&c.log, &mut cur, &mut t, Some(&mut m), 0..25).await?;
    silence(&c.log, &mut cur, &mut t).await?;
    p.close(Some(4006), "").await?;
    let mut n = c.server.peer().await?;
    n.wait(0).await?;
    let new = n.transport().await?;
    t.ready(SSRC);
    t.rekey(&new.mode, n.key)?;
    n.binary(1, 25, &a.external_sender()?).await?;
    let (_, w) = welcome(&a, &mut n, GUEST).await?;
    n.transition(2, 30, 10, &w).await?;
    refused(&mut n, 10).await?;
    let mut member = a
        .prepare(&mut n, BOT, MEMBER, Creator::Member, 11, false)
        .await?;
    n.execute(11).await?;
    let _second = c.play(20, None).await?;
    markers(&c.log, &mut cur, &mut t, Some(&mut member), 0..20).await?;
    c.delete().await
}

async fn advance(p: &mut Peer, m: &mut Member, batch: &[u8], id: u16) -> Result<()> {
    let commit = propose(p, batch).await?;
    m.session.process_proposals(
        ProposalsOperationType::APPEND,
        &batch[1..],
        Some(&[BOT, MEMBER, GUEST]),
    )?;
    ensure!(m.session.process_commit(&commit)?, "epoch commit ignored");
    m.session.prepare_transition(0, 1)?;
    p.transition(7, 29, id, &commit).await
}

compare!(s26, transitions);
async fn transitions() -> Result<()> {
    let (c, mut p, mut t, a) = start().await?;
    let mut m = a
        .prepare(&mut p, BOT, MEMBER, Creator::Bot, 6, true)
        .await?;
    let _track = c.play(120, None).await?;
    ensure!(
        p.wait(23).await?.json().context("op 23")?["d"]["transition_id"] == 6,
        "transition 6"
    );
    announce(&p, &[GUEST]).await?;
    advance(&mut p, &mut m, &proposals(false, &[add(&a, 1, GUEST)?])?, 7).await?;
    ensure!(
        p.wait(23).await?.json().context("op 23")?["d"]["transition_id"] == 7,
        "transition 7"
    );
    p.json(json!({"op":22,"d":{"transition_id":98}})).await?;
    sleep(Duration::from_secs(2)).await;
    ensure!(
        !c.log.since(0)?.iter().any(Entry::rtp),
        "key applied before execution"
    );
    p.json(json!({"op":22,"d":{"transition_id":6}})).await?;
    let mut cur = 0;
    markers(&c.log, &mut cur, &mut t, Some(&mut m), 0..10).await?;
    for i in [10, 50] {
        p.json(json!({"op":22,"d":{"transition_id":0}})).await?;
        if rust() {
            // DAVE-036 and 075. Same secret, same counter.
            markers(&c.log, &mut cur, &mut t, Some(&mut m), i..i + 40).await?;
        } else {
            let mut reset = 0;
            for _ in 0..40 {
                let b = packet(&c.log, &mut cur, &mut t).await?.opus;
                if b.get(b.len().saturating_sub(4)) == Some(&1) {
                    reset += 1;
                }
            }
            ensure!(reset == 1, "DAVE-036, recommencements {reset}");
        }
    }
    c.delete().await
}

async fn leave(p: &Peer) -> Result<()> {
    p.json(json!({"op":13,"d":{"user_id":MEMBER.to_string()}}))
        .await?;
    p.json(json!({"op":24,"d":{"epoch":1,"protocol_version":1}}))
        .await?;
    p.json(json!({"op":21,"d":{"transition_id":0,"protocol_version":1}}))
        .await
}

async fn resumed(
    log: &Journal,
    cur: &mut usize,
    t: &mut Transport,
    m: &mut Member,
    range: std::ops::RangeInclusive<u32>,
) -> Result<()> {
    let mut first = packet(log, cur, t).await?;
    m.decrypt(&mut first)?;
    let at = position(&first.opus)?;
    ensure!(range.contains(&at), "resume at marker {at}");
    markers(log, cur, t, Some(m), at + 1..at + 100).await
}

compare!(s35, comeback);
async fn comeback() -> Result<()> {
    // DAVE-049. Return before the 60 s. The track waited on Lavalink, advanced on ours.
    for (creator, id) in [
        (Creator::Bot, 0),
        (Creator::Bot, 10),
        (Creator::Member, 0),
        (Creator::Member, 10),
    ] {
        let (c, mut p, mut t, a) = start().await?;
        let mut m = a
            .prepare(&mut p, BOT, MEMBER, Creator::Bot, 6, true)
            .await?;
        p.execute(6).await?;
        let _track = c.play(3000, None).await?;
        let mut cur = 0;
        markers(&c.log, &mut cur, &mut t, Some(&mut m), 0..50).await?;
        leave(&p).await?;
        sleep(Duration::from_secs(10)).await;
        let mut next = 50;
        for old in c.log.since(cur)?.iter().filter(|e| e.rtp()) {
            let mut old = t.open(&old.bytes)?;
            m.decrypt(&mut old)?;
            ensure!(position(&old.opus)? == next, "order at start");
            next += 1;
        }
        ensure!(next < 100, "audio sent without a listener, marker {next}");
        cur = c.log.mark();
        let mut m = a.prepare(&mut p, BOT, MEMBER, creator, id, true).await?;
        if id != 0 {
            p.execute(id).await?;
        }
        let range = if rust() { 380..=600 } else { next..=next };
        resumed(&c.log, &mut cur, &mut t, &mut m, range).await?;
        c.delete().await?;
    }
    Ok(())
}

compare!(s34, alone);
async fn alone() -> Result<()> {
    // DAVE-049. Reset of the last member, then return of a listener.
    let (c, mut p, mut t, a) = start().await?;
    let mut m = a
        .prepare(&mut p, BOT, MEMBER, Creator::Bot, 6, true)
        .await?;
    p.execute(6).await?;
    let _track = c.play(6000, None).await?;
    let mut cur = 0;
    markers(&c.log, &mut cur, &mut t, Some(&mut m), 0..50).await?;
    leave(&p).await?;
    // Let Koe's queue (DAVE-047) go out before counting.
    sleep(Duration::from_secs(1)).await;
    let quiet = c.log.mark();
    let calls = c.calls().unwrap_or_default();
    sleep(Duration::from_secs(75)).await;
    ensure!(
        !c.log.since(quiet)?.iter().any(Entry::rtp),
        "audio sent without a key"
    );
    if native_only() {
        let read = c.calls().unwrap_or_default() - calls;
        ensure!((3500..=3800).contains(&read), "track frozen, {read} frames");
    }
    ensure!(
        c.get().await?["state"]["connected"] == true,
        "voice cut off by being alone"
    );
    if rust() {
        ensure!(
            !c.log
                .since(quiet)?
                .iter()
                .filter_map(Entry::json)
                .any(|v| v["type"] == "TrackEndEvent"),
            "track stopped for lack of a listener"
        );
    } else {
        ensure!(
            event(&c.log, &mut 0, "TrackEndEvent").await?["reason"] == "cleanup",
            "VOX-099"
        );
    }
    // Packets sent before the silence, still encrypted with the old key.
    for old in c.log.since(cur)?.iter().filter(|e| e.rtp()) {
        t.open(&old.bytes)?;
    }
    cur = c.log.mark();
    let mut m = a
        .prepare(&mut p, BOT, MEMBER, Creator::Bot, 10, true)
        .await?;
    p.execute(10).await?;
    if rust() {
        // The same track, where it would be with a listener.
        resumed(&c.log, &mut cur, &mut t, &mut m, 3600..=4000).await?;
    } else {
        let _second = c.play(25, None).await?;
        markers(&c.log, &mut cur, &mut t, Some(&mut m), 0..25).await?;
    }
    c.delete().await
}
