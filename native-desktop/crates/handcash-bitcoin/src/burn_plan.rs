// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! 1Sat collectable tip classification & burn planner.
//! 1:1 port of `src/wallet/collectableTipKind.ts` (`classifyTipKind`) and `src/wallet/burnPlan.ts`.

use serde::{Deserialize, Serialize};

const P2PKH_PREFIX: &str = "76a914";
const P2PKH_SUFFIX: &str = "88ac";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TipKind {
    CovenantLocked { locking_script: String },
    P2pkh { locking_script: String },
    Unknown,
}

/// True when hex contains a 25-byte P2PKH branch on a byte boundary.
pub fn has_spendable_p2pkh_branch(script_hex: &str) -> bool {
    let script = script_hex.trim().to_ascii_lowercase();
    if script.is_empty() || !script.len().is_multiple_of(2) || !script.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return false;
    }
    let mut offset = 0usize;
    while let Some(rel) = script[offset..].find(P2PKH_PREFIX) {
        let idx = offset + rel;
        if idx + 50 > script.len() {
            break;
        }
        if idx.is_multiple_of(2) && script[idx + 46..idx + 50] == *P2PKH_SUFFIX {
            return true;
        }
        offset = idx + 1;
    }
    false
}

/// Classify a collectable locking script as spendable P2PKH, covenant-locked, or unknown.
pub fn classify_tip_kind(locking_script: Option<&str>) -> TipKind {
    let raw = match locking_script {
        Some(s) => s.trim(),
        None => return TipKind::Unknown,
    };
    let hex = raw
        .strip_prefix("0x")
        .or_else(|| raw.strip_prefix("0X"))
        .unwrap_or(raw);
    if hex.is_empty() {
        return TipKind::Unknown;
    }
    if has_spendable_p2pkh_branch(hex) {
        return TipKind::P2pkh {
            locking_script: hex.to_string(),
        };
    }
    if hex.len() >= 80 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return TipKind::CovenantLocked {
            locking_script: hex.to_string(),
        };
    }
    TipKind::Unknown
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BurnRefusalReason {
    NoTips,
    UnknownLock,
    CovenantLocked,
    NotOwned,
    NotOneSat,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BurnTipInput {
    pub outpoint: String,
    pub satoshis: u64,
    pub locking_script: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BurnInput {
    pub outpoint: String,
    pub satoshis: u64,
    pub locking_script: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "path", rename_all = "camelCase")]
pub enum OneSatBurnPlan {
    Refuse {
        reason: BurnRefusalReason,
    },
    BurnOneSat {
        inputs: Vec<BurnInput>,
        recover_satoshis: u64,
    },
}

/// Output value that terminates item identity while preserving asset sats.
pub fn burn_recovery_output_satoshis(recover_satoshis: u64) -> u64 {
    if recover_satoshis == 0 {
        0
    } else {
        recover_satoshis.max(2)
    }
}

/// Plan destruction of ordinal identity while preserving its physical sats.
pub fn plan_one_sat_burn<F>(tips: &[BurnTipInput], owns_locking_script: F) -> OneSatBurnPlan
where
    F: Fn(&str) -> bool,
{
    if tips.is_empty() {
        return OneSatBurnPlan::Refuse {
            reason: BurnRefusalReason::NoTips,
        };
    }
    let mut inputs = Vec::with_capacity(tips.len());
    for tip in tips {
        if tip.satoshis != 1 {
            return OneSatBurnPlan::Refuse {
                reason: BurnRefusalReason::NotOneSat,
            };
        }
        let script = match classify_tip_kind(tip.locking_script.as_deref()) {
            TipKind::CovenantLocked { .. } => {
                return OneSatBurnPlan::Refuse {
                    reason: BurnRefusalReason::CovenantLocked,
                };
            }
            TipKind::Unknown => {
                return OneSatBurnPlan::Refuse {
                    reason: BurnRefusalReason::UnknownLock,
                };
            }
            TipKind::P2pkh { locking_script } => locking_script,
        };
        if !owns_locking_script(&script) {
            return OneSatBurnPlan::Refuse {
                reason: BurnRefusalReason::NotOwned,
            };
        }
        inputs.push(BurnInput {
            outpoint: tip.outpoint.clone(),
            satoshis: 1,
            locking_script: script,
        });
    }
    let recover_satoshis = inputs.len() as u64;
    OneSatBurnPlan::BurnOneSat {
        inputs,
        recover_satoshis,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn own_p2pkh() -> String {
        format!("76a914{}88ac", "11".repeat(20))
    }

    fn covenant() -> String {
        "51".repeat(50)
    }

    // Ported 1:1 from `src/wallet/burnPlan.test.ts`
    #[test]
    fn packs_selected_one_sat_tips_into_one_value_conserving_recovery_output() {
        let plan = plan_one_sat_burn(
            &[
                BurnTipInput {
                    outpoint: format!("{}.0", "09".repeat(32)),
                    satoshis: 1,
                    locking_script: Some(own_p2pkh()),
                },
                BurnTipInput {
                    outpoint: format!("{}.0", "10".repeat(32)),
                    satoshis: 1,
                    locking_script: Some(own_p2pkh()),
                },
            ],
            |_| true,
        );
        match plan {
            OneSatBurnPlan::BurnOneSat {
                recover_satoshis,
                inputs,
            } => {
                assert_eq!(recover_satoshis, 2);
                assert_eq!(inputs.len(), 2);
            }
            other => panic!("expected BurnOneSat, got {other:?}"),
        }
    }

    #[test]
    fn tops_a_single_item_up_to_a_multi_sat_output_so_its_origin_ends() {
        let plan = plan_one_sat_burn(
            &[BurnTipInput {
                outpoint: format!("{}.0", "20".repeat(32)),
                satoshis: 1,
                locking_script: Some(own_p2pkh()),
            }],
            |_| true,
        );
        match plan {
            OneSatBurnPlan::BurnOneSat {
                recover_satoshis, ..
            } => {
                assert_eq!(recover_satoshis, 1);
                assert_eq!(burn_recovery_output_satoshis(recover_satoshis), 2);
            }
            other => panic!("expected BurnOneSat, got {other:?}"),
        }
    }

    #[test]
    fn refuses_non_one_sat_covenant_and_non_owned_collectable_inputs() {
        assert_eq!(
            plan_one_sat_burn(
                &[BurnTipInput {
                    outpoint: "a.0".into(),
                    satoshis: 2,
                    locking_script: Some(own_p2pkh()),
                }],
                |_| true,
            ),
            OneSatBurnPlan::Refuse {
                reason: BurnRefusalReason::NotOneSat,
            }
        );
        assert_eq!(
            plan_one_sat_burn(
                &[BurnTipInput {
                    outpoint: "a.0".into(),
                    satoshis: 1,
                    locking_script: Some(covenant()),
                }],
                |_| true,
            ),
            OneSatBurnPlan::Refuse {
                reason: BurnRefusalReason::CovenantLocked,
            }
        );
        assert_eq!(
            plan_one_sat_burn(
                &[BurnTipInput {
                    outpoint: "a.0".into(),
                    satoshis: 1,
                    locking_script: Some(own_p2pkh()),
                }],
                |_| false,
            ),
            OneSatBurnPlan::Refuse {
                reason: BurnRefusalReason::NotOwned,
            }
        );
    }
}
