//! Decides where a model runs. Pure functions, no I/O.
//!
//! Splitting a model by layers adds memory, not speed: the PCs work one after
//! the other. So one PC is always preferred when the model fits there.

/// Left free on each PC for the system and other programs.
const RESERVE: u64 = 1_000_000_000;
/// Compute buffers of the engine, estimated.
const LOCAL_OVERHEAD: u64 = 600_000_000;
const PEER_OVERHEAD: u64 = 300_000_000;

#[derive(Clone, Copy, Debug)]
pub struct Model {
    pub bytes: u64,
    pub layers: u32,
    /// Memory for attention state, per token of context.
    pub state_per_token: u64,
}

impl Model {
    pub fn need(&self, context: u32) -> u64 {
        self.bytes + self.state_per_token * context as u64
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Plan {
    Local,
    /// `peer_layers` of the `layers + 1` parts (the output counts as one) run
    /// on the other PC.
    Split { peer_layers: u32 },
    /// Not enough memory, with the number of bytes missing.
    TooBig { missing: u64 },
}

/// `peer_free` is `None` when there is no reachable second PC.
pub fn plan(model: Model, context: u32, local_free: u64, peer_free: Option<u64>) -> Plan {
    let need = model.need(context);
    let local = local_free.saturating_sub(RESERVE + LOCAL_OVERHEAD);
    if need <= local {
        return Plan::Local;
    }
    let peer = peer_free.unwrap_or(0).saturating_sub(RESERVE + PEER_OVERHEAD);
    let parts = model.layers as u64 + 1;
    let part = need.div_ceil(parts);
    // Each PC holds whole layers only.
    let peer_max = (peer / part).min(parts);
    let local_max = (local / part).min(parts);
    if peer_max + local_max < parts {
        return Plan::TooBig { missing: (parts - peer_max - local_max) * part };
    }
    // In proportion to free memory, within what fits on each side.
    let wanted = (parts as u128 * peer as u128 / (peer as u128 + local as u128)) as u64;
    Plan::Split { peer_layers: wanted.clamp(parts - local_max, peer_max) as u32 }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1_000_000_000;
    const M: Model = Model { bytes: 18 * GB, layers: 47, state_per_token: 0 };

    #[test]
    fn one_pc_wins_when_it_fits() {
        assert_eq!(plan(M, 0, 20 * GB, Some(64 * GB)), Plan::Local);
    }

    #[test]
    fn equal_pcs_split_evenly() {
        let Plan::Split { peer_layers } = plan(M, 0, 12 * GB, Some(12 * GB)) else { panic!() };
        assert!((23..=25).contains(&peer_layers), "{peer_layers}");
    }

    #[test]
    fn everything_moves_when_local_is_full() {
        assert_eq!(plan(M, 0, GB, Some(32 * GB)), Plan::Split { peer_layers: 48 });
    }

    #[test]
    fn too_big_reports_what_is_missing() {
        assert!(matches!(plan(M, 0, 8 * GB, None), Plan::TooBig { missing } if missing > 10 * GB));
        assert!(matches!(plan(M, 0, 8 * GB, Some(8 * GB)), Plan::TooBig { .. }));
    }

    #[test]
    fn context_counts() {
        let m = Model { bytes: 4 * GB, layers: 9, state_per_token: 1_000_000 };
        assert_eq!(plan(m, 1000, 8 * GB, None), Plan::Local);
        assert!(matches!(plan(m, 10_000, 8 * GB, None), Plan::TooBig { .. }));
    }

    #[test]
    fn a_split_always_fits_on_both_sides() {
        for local in 0..30 {
            for peer in 0..30 {
                if let Plan::Split { peer_layers } = plan(M, 0, local * GB, Some(peer * GB)) {
                    let part = M.bytes / 48;
                    assert!(peer_layers as u64 * part <= peer * GB);
                    assert!((48 - peer_layers as u64) * part <= local * GB);
                }
            }
        }
    }
}
