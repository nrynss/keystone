use keystone::bench;

#[test]
fn rejects_bad_arguments_and_preserves_existing_data() {
    let args = |xs: &[&str]| xs.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    for xs in [
        vec![],
        vec!["--data", ".", "--students", "0"],
        vec!["--data", ".", "--students", "1", "--students", "2"],
        vec!["--data", ".", "--students", "abc"],
    ] {
        assert!(bench::parse_args(&args(&xs)).is_err());
    }
    let dir = tempfile::tempdir().unwrap();
    let existing = dir.path().join("student-0.rl");
    std::fs::write(&existing, b"existing learner data").unwrap();
    bench::run(dir.path(), 2).unwrap();
    assert_eq!(std::fs::read(&existing).unwrap(), b"existing learner data");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}
