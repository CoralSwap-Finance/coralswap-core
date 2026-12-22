//! Central path validation for all path-accepting entry points.

use soroban_sdk::{Address, Vec};

use crate::errors::RouterError;

/// Maximum allowed hops in a swap path.
pub const MAX_PATH_LENGTH: u32 = 3;

/// Validate a swap path: non-empty, at least 2 tokens, and within hop cap.
pub fn validate_path(path: &Vec<Address>) -> Result<u32, RouterError> {
    if path.is_empty() || path.len() < 2 {
        return Err(RouterError::InvalidPath);
    }
    let hops = path.len() - 1;
    if hops > MAX_PATH_LENGTH {
        return Err(RouterError::PathTooLong);
    }
    Ok(hops)
}

#[cfg(test)]
mod tests {
    use super::*;
    use soroban_sdk::{testutils::Address as _, Env};

    #[test]
    fn test_path_validation() {
        let env = Env::default();

        let path = Vec::from_array(&env, [Address::generate(&env), Address::generate(&env)]);
        assert_eq!(validate_path(&path).unwrap(), 1);

        let path = Vec::from_array(
            &env,
            [
                Address::generate(&env),
                Address::generate(&env),
                Address::generate(&env),
                Address::generate(&env),
            ],
        );
        assert_eq!(validate_path(&path).unwrap(), 3);

        let too_long = Vec::from_array(
            &env,
            [
                Address::generate(&env),
                Address::generate(&env),
                Address::generate(&env),
                Address::generate(&env),
                Address::generate(&env),
            ],
        );
        assert_eq!(validate_path(&too_long), Err(RouterError::PathTooLong));
    }

    #[test]
    fn test_empty_or_short_path_rejected() {
        let env = Env::default();
        let empty: Vec<Address> = Vec::new(&env);
        assert_eq!(validate_path(&empty), Err(RouterError::InvalidPath));

        let one = Vec::from_array(&env, [Address::generate(&env)]);
        assert_eq!(validate_path(&one), Err(RouterError::InvalidPath));
    }
}
