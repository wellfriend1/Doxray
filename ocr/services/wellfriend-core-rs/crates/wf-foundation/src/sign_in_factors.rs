//! QF-7010: the one sign-in factor policy every Rust gate asks.
//!
//! A regular account completes sign-in with ONE verified factor: the e-mail
//! sign-in code (`session."otpVerifiedAt"`) or the authenticator / backup
//! code (`session."twoFactorVerifiedAt"`). Once either stamp exists, neither
//! requirement is pending.
//!
//! The private admin owner keeps the strict rule: each enabled factor must be
//! verified on its own session.
//!
//! The Go mirrors are `internal/nativeauth/sign_in_factor_policy.go` and
//! `internal/sessionidentity/sign_in_factor_policy.go`; all three must change
//! together.

/// `PRIVATE_ADMIN_OWNER_EMAIL`: Wellfriend's single, supreme account.
pub const PRIVATE_ADMIN_OWNER_EMAIL: &str = "demisuga01@gmail.com";

/// `isPrivateOwnerAccount(email)`: trimmed (JavaScript white space) and
/// lower-cased before comparing.
pub fn is_private_owner_email(email: &str) -> bool {
    crate::js::trim(email).to_lowercase() == PRIVATE_ADMIN_OWNER_EMAIL
}

/// What still stands between a session and full sign-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PendingFactors {
    pub login_otp: bool,
    pub two_factor: bool,
}

/// The account and session facts the policy reads.
#[derive(Debug, Clone, Copy)]
pub struct FactorState<'a> {
    pub email: &'a str,
    pub login_otp_required: bool,
    pub two_factor_enabled: bool,
    /// The e-mail sign-in code (or an e-mail-proving sign-in path) is
    /// verified on this session.
    pub otp_verified: bool,
    /// The authenticator or a backup code is verified on this session.
    pub two_factor_verified: bool,
}

/// The pending factors for a session under the sign-in factor policy.
pub fn pending_factors(state: FactorState<'_>) -> PendingFactors {
    let strict = PendingFactors {
        login_otp: state.login_otp_required && !state.otp_verified,
        two_factor: state.two_factor_enabled && !state.two_factor_verified,
    };
    if is_private_owner_email(state.email) {
        return strict;
    }
    if state.otp_verified || state.two_factor_verified {
        return PendingFactors::default();
    }
    strict
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(email: &str, otp: bool, factor: bool) -> FactorState<'_> {
        FactorState {
            email,
            login_otp_required: true,
            two_factor_enabled: true,
            otp_verified: otp,
            two_factor_verified: factor,
        }
    }

    const USER: &str = "someone@example.com";

    #[test]
    fn regular_user_with_totp_needs_either_factor() {
        assert_eq!(
            pending_factors(state(USER, false, false)),
            PendingFactors { login_otp: true, two_factor: true }
        );
        // E-mail code only.
        assert_eq!(pending_factors(state(USER, true, false)), PendingFactors::default());
        // Authenticator (or backup code) only.
        assert_eq!(pending_factors(state(USER, false, true)), PendingFactors::default());
        assert_eq!(pending_factors(state(USER, true, true)), PendingFactors::default());
    }

    #[test]
    fn regular_user_without_totp_needs_the_email_code() {
        let mut s = state(USER, false, false);
        s.two_factor_enabled = false;
        assert_eq!(pending_factors(s), PendingFactors { login_otp: true, two_factor: false });
        s.otp_verified = true;
        assert_eq!(pending_factors(s), PendingFactors::default());
        // Nothing required, nothing pending.
        let none = FactorState {
            email: USER,
            login_otp_required: false,
            two_factor_enabled: false,
            otp_verified: false,
            two_factor_verified: false,
        };
        assert_eq!(pending_factors(none), PendingFactors::default());
    }

    #[test]
    fn owner_needs_both_factors() {
        let owner = PRIVATE_ADMIN_OWNER_EMAIL;
        assert_eq!(
            pending_factors(state(owner, true, false)),
            PendingFactors { login_otp: false, two_factor: true }
        );
        assert_eq!(
            pending_factors(state(owner, false, true)),
            PendingFactors { login_otp: true, two_factor: false }
        );
        assert_eq!(pending_factors(state(owner, true, true)), PendingFactors::default());
        let shouted = format!("  {}\n", owner.to_uppercase());
        assert_eq!(
            pending_factors(state(&shouted, true, false)),
            PendingFactors { login_otp: false, two_factor: true }
        );
    }
}
