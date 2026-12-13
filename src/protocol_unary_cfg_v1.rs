//! Restricted source-plan CFG projection, not executable compiler MIR.
//! Await exits carry logical settlement obligations; physical cleanup,
//! spawn/call failure, ordinary source effects and runtime dispatch are not modeled.
use crate::protocol_unary_plan_v1::{Failure, Obligation, Operation, Plan};
use std::collections::{BTreeMap, BTreeSet};

const MAX_STEPS: usize = 512;
const MAX_BLOCKS: usize = 4 * MAX_STEPS + 1;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Block {
    Step { source: usize, next: usize },
    Await { source: usize, success: usize, error: usize, timeout: usize, cancel: usize },
    Failure { source: usize, outcome: Failure, obligations: Vec<Obligation> },
    Success,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cfg {
    pub entry: usize,
    pub blocks: Vec<Block>,
}

/// Materialize the projected success spine and distinct terminal failure exits.
/// Obligations are a set, not a prescribed destruction order.
pub fn lower(plan: &Plan) -> Result<Cfg, &'static str> {
    let steps = plan.steps();
    if steps.len() > MAX_STEPS { return Err("step budget"); }
    let mut blocks = Vec::with_capacity(steps.len() + 1);
    let mut exits = Vec::new();
    for (source, step) in steps.iter().enumerate() {
        match &step.operation {
            Operation::Await { failures, .. } => {
                let first = steps.len() + 1 + exits.len();
                for f in failures {
                    exits.push(Block::Failure { source, outcome: f.outcome,
                        obligations: f.obligations.clone() });
                }
                blocks.push(Block::Await { source, success: source + 1, error: first,
                    timeout: first + 1, cancel: first + 2 });
            }
            _ => blocks.push(Block::Step { source, next: source + 1 }),
        }
    }
    blocks.push(Block::Success);
    blocks.extend(exits);
    let cfg = Cfg { entry: 0, blocks };
    verify(plan, &cfg)?;
    Ok(cfg)
}

fn insert(live: &mut BTreeMap<usize, Obligation>, site: usize, value: Obligation)
    -> Result<(), &'static str> {
    if live.insert(site, value).is_some() { return Err("duplicate authority"); }
    Ok(())
}
fn take(live: &mut BTreeMap<usize, Obligation>, site: usize, expected: Obligation)
    -> Result<(), &'static str> {
    if live.remove(&site) != Some(expected) { return Err("authority mismatch"); }
    Ok(())
}
/// Independent traversal of submitted CFG plus the checked source plan.
/// Does not reconstruct and compare the generator's block numbering.
/// Recomputes live ownership from successful operations, verifies all exits,
/// disallows skipped/duplicated operations and unreachable/aliased blocks.
pub fn verify(plan: &Plan, cfg: &Cfg) -> Result<(), &'static str> {
    let steps = plan.steps();
    if steps.len() > MAX_STEPS || cfg.blocks.is_empty() || cfg.blocks.len() > MAX_BLOCKS {
        return Err("graph budget");
    }
    let mut visited = BTreeSet::new();
    let mut live = BTreeMap::new();
    let mut pc = cfg.entry;
    for (source, step) in steps.iter().enumerate() {
        if !visited.insert(pc) { return Err("cycle or shared block"); }
        let block = cfg.blocks.get(pc).ok_or("missing block")?;
        let site = step.site;
        match (&step.operation, block) {
            (Operation::Spawn { handle, .. }, Block::Step { source: origin, next }) if *origin == source => {
                insert(&mut live, site, Obligation::Owner { site, binding: handle.clone() })?;
                pc = *next;
            }
            (Operation::Call { handle, ticket, .. }, Block::Step { source: origin, next }) if *origin == source => {
                take(&mut live, site, Obligation::Owner { site, binding: handle.clone() })?;
                insert(&mut live, site, Obligation::Pending { site, binding: ticket.clone() })?;
                pc = *next;
            }
            (Operation::Await { ticket, successor, .. },
                Block::Await { source: origin, success, error, timeout, cancel }) if *origin == source => {
                let expected: Vec<_> = live.values().cloned().collect();
                for (target, kind) in [(*error, Failure::Error), (*timeout, Failure::Timeout), (*cancel, Failure::Cancel)] {
                    if !visited.insert(target) { return Err("aliased failure exit"); }
                    match cfg.blocks.get(target) {
                        Some(Block::Failure { source: origin, outcome, obligations })
                            if *origin == source && *outcome == kind && obligations == &expected => {}
                        _ => return Err("failure obligation mismatch"),
                    }
                }
                take(&mut live, site, Obligation::Pending { site, binding: ticket.clone() })?;
                insert(&mut live, site, Obligation::Owner { site, binding: successor.clone() })?;
                pc = *success;
            }
            (Operation::Complete { handle, .. }, Block::Step { source: origin, next }) if *origin == source => {
                take(&mut live, site, Obligation::Owner { site, binding: handle.clone() })?;
                pc = *next;
            }
            _ => return Err("source operation mismatch"),
        }
    }
    if !live.is_empty() || !visited.insert(pc) || cfg.blocks.get(pc) != Some(&Block::Success) {
        return Err("invalid success exit");
    }
    if visited.len() != cfg.blocks.len() { return Err("unreachable block"); }
    Ok(())
}
