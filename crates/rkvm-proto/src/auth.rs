/// Shortest device password that can be set. Passwords set earlier keep working.
pub const MIN_PASSWORD_CHARS: usize = 8;
/// bcrypt ignores everything after 72 bytes, so a longer password would also
/// be accepted with a wrong ending.
pub const MAX_PASSWORD_BYTES: usize = 72;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasswordProblem {
    TooShort,
    TooLong,
}

/// Why `password` cannot be used as a new device password.
pub fn password_problem(password: &str) -> Option<PasswordProblem> {
    if password.chars().count() < MIN_PASSWORD_CHARS {
        Some(PasswordProblem::TooShort)
    } else if password.len() > MAX_PASSWORD_BYTES {
        Some(PasswordProblem::TooLong)
    } else {
        None
    }
}
