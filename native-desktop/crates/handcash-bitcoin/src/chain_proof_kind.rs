// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! How a transaction is known on this device — header digest vs unconfirmed cheque.
//! 1:1 port of `src/wallet/chainProofKind.ts`.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UnconfirmedAncestry {
    BodiesComplete,
    BodiesMissing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ChainProofKind {
    HeaderProven { height: u64 },
    Unconfirmed { ancestry: UnconfirmedAncestry },
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RefuseReason {
    UnknownProof,
    MissingBodies,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "ride", rename_all = "kebab-case")]
pub enum AncestryRide {
    MerkleToHeader { height: u64 },
    UnconfirmedBodies,
    Refuse { reason: RefuseReason },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BeefGap {
    None,
    UnconfirmedParents,
    MissingBodies,
}

/// May this output fund a new signed tx?
pub fn may_select_as_input(proof: ChainProofKind) -> bool {
    match proof {
        ChainProofKind::HeaderProven { .. } => true,
        ChainProofKind::Unconfirmed { ancestry } => ancestry == UnconfirmedAncestry::BodiesComplete,
        ChainProofKind::Unknown => false,
    }
}

/// What a child spend must carry so the payee/miner can SPV-verify.
pub fn ancestry_ride_for_spend(proof: ChainProofKind) -> AncestryRide {
    match proof {
        ChainProofKind::HeaderProven { height } => AncestryRide::MerkleToHeader { height },
        ChainProofKind::Unconfirmed { ancestry } => match ancestry {
            UnconfirmedAncestry::BodiesComplete => AncestryRide::UnconfirmedBodies,
            UnconfirmedAncestry::BodiesMissing => AncestryRide::Refuse {
                reason: RefuseReason::MissingBodies,
            },
        },
        ChainProofKind::Unknown => AncestryRide::Refuse {
            reason: RefuseReason::UnknownProof,
        },
    }
}

/// Hard finality — inclusion under a header we store. Arcade/indexer is not this.
pub fn is_header_final(proof: ChainProofKind) -> bool {
    matches!(proof, ChainProofKind::HeaderProven { .. })
}

/// Map a BEEF ancestry gap onto proof kind.
pub fn proof_kind_from_beef_gap(gap: BeefGap) -> ChainProofKind {
    match gap {
        BeefGap::MissingBodies => ChainProofKind::Unconfirmed {
            ancestry: UnconfirmedAncestry::BodiesMissing,
        },
        BeefGap::None | BeefGap::UnconfirmedParents => ChainProofKind::Unconfirmed {
            ancestry: UnconfirmedAncestry::BodiesComplete,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINED: ChainProofKind = ChainProofKind::HeaderProven { height: 900_001 };
    const CHAINED: ChainProofKind = ChainProofKind::Unconfirmed {
        ancestry: UnconfirmedAncestry::BodiesComplete,
    };
    const STUB: ChainProofKind = ChainProofKind::Unconfirmed {
        ancestry: UnconfirmedAncestry::BodiesMissing,
    };

    // Ported 1:1 from `src/wallet/chainProofKind.test.ts`
    #[test]
    fn lets_header_proven_and_complete_body_unconfirmed_coins_fund_a_child() {
        assert!(may_select_as_input(MINED));
        assert!(may_select_as_input(CHAINED));
        assert!(!may_select_as_input(STUB));
        assert!(!may_select_as_input(ChainProofKind::Unknown));
    }

    #[test]
    fn rides_merkle_against_headers_for_mined_coins_bodies_for_unconfirmed() {
        assert_eq!(
            ancestry_ride_for_spend(MINED),
            AncestryRide::MerkleToHeader { height: 900_001 }
        );
        assert_eq!(
            ancestry_ride_for_spend(CHAINED),
            AncestryRide::UnconfirmedBodies
        );
        assert_eq!(
            ancestry_ride_for_spend(STUB),
            AncestryRide::Refuse {
                reason: RefuseReason::MissingBodies,
            }
        );
        assert_eq!(
            ancestry_ride_for_spend(ChainProofKind::Unknown),
            AncestryRide::Refuse {
                reason: RefuseReason::UnknownProof,
            }
        );
    }

    #[test]
    fn does_not_treat_arcade_or_indexer_presence_as_header_finality() {
        assert!(is_header_final(MINED));
        assert!(!is_header_final(CHAINED));
    }

    #[test]
    fn maps_beef_with_parent_merkle_as_chainable_unconfirmed_not_missing() {
        assert_eq!(proof_kind_from_beef_gap(BeefGap::None), CHAINED);
        assert_eq!(
            proof_kind_from_beef_gap(BeefGap::UnconfirmedParents),
            CHAINED
        );
        assert_eq!(proof_kind_from_beef_gap(BeefGap::MissingBodies), STUB);
    }
}
