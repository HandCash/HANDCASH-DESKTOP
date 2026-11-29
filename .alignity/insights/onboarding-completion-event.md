---
name: onboarding-completion-event
when: changing native sign-in, restore or protection completion
if: native-desktop/crates/handcash-app/src/ui/auth.rs
---
Finish all post-protection onboarding paths with AppEvent::Created, including scan sign-in and recovery; AppEvent::Unlocked is ignored in Onboarding. Verify completion from fresh, recovery-only and locked app states with synthetic profiles.
