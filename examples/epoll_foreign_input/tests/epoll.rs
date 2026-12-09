#[test]
fn epoll_source_feeds_the_foreign_input() {
    let total = epoll_foreign_input::run(&[1, 2, 4, 8, 16]).expect("example runs");
    assert_eq!(total, 31);
}
