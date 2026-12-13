//! Replay verified projected CFG exits against the actual logical host ledger.
//! No runtime scheduler, physical refund, or compiled guest claims.
#[path = "../src/protocol_session_ledger_v1.rs"]
mod protocol_session_ledger_v1;
use atto_compiler::actor_protocol_typestate::{inspect_source, Response};
use atto_compiler::protocol_unary_plan_v1::{inspect, Failure, Obligation, Operation};
use atto_compiler::protocol_unary_cfg_v1::{lower, verify, Block};
use atto_compiler::protocol_settlement_ir_v1::{self as settlement, Instruction};
use protocol_session_ledger_v1::{Cancellation, Handle, Ledger, Pending, Rule};
use std::{collections::BTreeMap, sync::Arc};
const SOURCE: &str = include_str!("fixtures/actor-protocol-typestate-v1/file-session-static-valid.atto");
enum Live {
    Owner(String, Arc<Handle>),
    Pending(String, Arc<Pending>, String),
}
fn pair() -> String {
    format!("{}{}", SOURCE.split_once("pub fnc main").unwrap().0, r#"
        pub fnc main(): int {
            val left = await spawn FileServer();
            val right = await spawn FileServer();
            val l = left.call(OpenFile());
            val r = right.call(OpenFile());
            val (_, ro) = await r?;
            val (_, lo) = await l?;
            val lc = lo.call(CloseFile());
            val (_, lf) = await lc?;
            lf.complete_protocol();
            val rc = ro.call(CloseFile());
            val (_, rf) = await rc?;
            rf.complete_protocol();
            return 0;
        }
    "#)
}
fn replay(source: &str, target: usize, outcome: Failure, phases: &[usize], reverse: bool) {
    let index = inspect_source(source).unwrap().unwrap();
    let p = inspect(source).unwrap().unwrap();
    let cfg = lower(&p).unwrap();
    verify(&p, &cfg).unwrap();
    let protocol = &index.protocols["FileSession"];
    let graph = protocol.transitions.iter().map(|t| {
        let Response::Unary(reply) = &t.response else { panic!("not unary"); };
        Rule { from: t.from.clone(), request: t.message.clone(), to: t.to.clone(), reply: reply.clone() }
    }).collect();
    let ledger = Ledger::new(&protocol.initial, "Closed", 3, 512, graph).unwrap();
    // Unrelated host authority, not part of the source plan's cleanup set.
    let sentinel = ledger.open().unwrap();
    let mut live = BTreeMap::new();
    let mut pc = cfg.entry;
    loop {
        match &cfg.blocks[pc] {
            Block::Step { source, next } | Block::Spawn { source, success: next, .. } | Block::Call { source, success: next, .. } => {
                let s = &p.steps()[*source];
                match &s.operation {
                    Operation::Spawn { handle, initial, .. } => {
                        let h = ledger.open().unwrap();
                        assert_eq!(h.state(), initial.name());
                        assert!(live.insert(s.site, Live::Owner(handle.clone(), h)).is_none());
                    }
                    Operation::Call { edge, handle, ticket } => {
                        let Live::Owner(binding, h) = live.remove(&s.site).unwrap() else { panic!("owner"); };
                        assert_eq!(&binding, handle);
                        assert_eq!(h.state(), edge.from.name());
                        let t = ledger.prepare(&h, &edge.request).unwrap();
                        assert!(!ledger.abort(&h));
                        assert!(live.insert(s.site, Live::Pending(ticket.clone(), t, edge.reply.clone())).is_none());
                    }
                    Operation::Complete { handle, state } => {
                        let Live::Owner(binding, h) = live.remove(&s.site).unwrap() else { panic!("owner"); };
                        assert_eq!(&binding, handle);
                        assert_eq!(h.state(), state.name());
                        assert!(ledger.complete(&h));
                        assert!(!ledger.complete(&h));
                    }
                    _ => panic!("not ordinary step"),
                }
                pc = *next;
            }
            Block::Await { source, success, error, timeout, cancel } => {
                if *source == target {
                    pc = match outcome { Failure::Error => *error, Failure::Timeout => *timeout, Failure::Cancel => *cancel, _ => panic!("not await outcome") };
                    break;
                }
                let s = &p.steps()[*source];
                let Operation::Await { edge, ticket, successor, .. } = &s.operation else { panic!("await"); };
                let Live::Pending(binding, t, reply) = live.remove(&s.site).unwrap() else { panic!("ticket"); };
                assert_eq!(&binding, ticket);
                assert_eq!(reply, edge.reply);
                assert!(ledger.admit(&t) && ledger.commit(&t));
                let h = ledger.reply(&t, &reply).unwrap();
                assert_eq!(h.state(), edge.to.name());
                assert!(ledger.reply(&t, &reply).is_none());
                assert!(live.insert(s.site, Live::Owner(successor.clone(), h)).is_none());
                pc = *success;
            }
            _ => panic!("target not reached"),
        }
    }
    let Block::Failure { source: origin, outcome: kind, obligations } = &cfg.blocks[pc] else { panic!("failure exit"); };
    assert_eq!((*origin, *kind), (target, outcome));
    assert_eq!(obligations.len(), live.len());
    let mut selected = BTreeMap::new();
    let mut phase_iter = phases.iter();
    for (&site, entry) in &live {
        if let Live::Pending(_, t, _) = entry {
            let phase = *phase_iter.next().unwrap();
            if phase >= 1 { assert!(ledger.admit(t)); }
            if phase == 2 { assert!(ledger.commit(t)); }
            selected.insert(site, [Cancellation::NotAdmitted, Cancellation::OutcomeUnknown, Cancellation::Committed][phase]);
        }
    }
    assert!(phase_iter.next().is_none());
    let mut program = settlement::lower(&p, &cfg).unwrap();
    if reverse { for exit in &mut program.exits { exit.instructions.reverse(); } }
    settlement::verify(&p, &cfg, &program).unwrap();
    let exit = program.exits.into_iter().find(|exit| exit.block == pc).unwrap();
    for instruction in exit.instructions {
        match instruction {
            Instruction::AbortOwner { site, binding } => {
                let Live::Owner(name, h) = live.remove(&site).unwrap() else { panic!("owner obligation"); };
                assert_eq!(name, binding);
                assert!(ledger.abort(&h));
                assert!(!ledger.abort(&h) && !ledger.complete(&h));
            }
            Instruction::CancelPending { site, binding } => {
                let Live::Pending(name, t, reply) = live.remove(&site).unwrap() else { panic!("pending obligation"); };
                assert_eq!(name, binding);
                assert_eq!(ledger.cancel_outcome(&t), selected.remove(&site).unwrap());
                assert_eq!(ledger.cancel_outcome(&t), Cancellation::Rejected);
                assert!(!ledger.admit(&t) && !ledger.commit(&t));
                assert!(ledger.reply(&t, &reply).is_none());
            }
        }
    }
    assert!(live.is_empty() && selected.is_empty());
    // Exactly two free slots, and the unrelated sentinel remains valid.
    let a = ledger.open().unwrap();
    let b = ledger.open().unwrap();
    assert!(ledger.open().is_none());
    assert!(ledger.abort(&sentinel));
    assert!(!ledger.abort(&sentinel));
    let c = ledger.open().unwrap();
    assert!(ledger.open().is_none());
    assert!(ledger.abort(&a) && ledger.abort(&b) && ledger.abort(&c));
}

fn exercise(source: &str) -> usize {
    let p = inspect(source).unwrap().unwrap();
    let cfg = lower(&p).unwrap();
    let mut count = 0;
    for block in &cfg.blocks {
        let Block::Failure { source: target, outcome, obligations } = block else { continue; };
        if !matches!(outcome, Failure::Error | Failure::Timeout | Failure::Cancel) { continue; }
        let pending = obligations.iter().filter(|o| matches!(o, Obligation::Pending { .. })).count();
        assert!((1..=2).contains(&pending));
        for i in 0..3usize.pow(pending as u32) {
            let phases: Vec<_> = (0..pending).map(|j| i / 3usize.pow(j as u32) % 3).collect();
            for &reverse in if obligations.len() > 1 { &[false, true][..] } else { &[false][..] } {
                replay(source, *target, *outcome, &phases, reverse);
                count += 1;
            }
        }
    }
    count
}
#[test]
fn every_single_session_failure_exit_and_phase() {
    assert_eq!(exercise(SOURCE), 36);
}
#[test]
fn every_interleaved_failure_exit_phase_and_cleanup_order() {
    assert_eq!(exercise(&pair()), 99);
    println!("PASS protocol CFG failure replay cases=135 HOST_ONLY");
}
