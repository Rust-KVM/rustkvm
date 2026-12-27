use rkvm_proto::auth::{PasswordProblem, password_problem};

#[test]
fn new_password_length_limits() {
    assert_eq!(password_problem(""), Some(PasswordProblem::TooShort));
    assert_eq!(password_problem("1234567"), Some(PasswordProblem::TooShort));
    assert_eq!(password_problem("12345678"), None);
    assert_eq!(password_problem("密码要好记也要够长"), None);
    assert_eq!(password_problem(&"a".repeat(72)), None);
    assert_eq!(password_problem(&"a".repeat(73)), Some(PasswordProblem::TooLong));
    assert_eq!(password_problem(&"密".repeat(25)), Some(PasswordProblem::TooLong));
}
