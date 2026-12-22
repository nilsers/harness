use tasks_eval_fixture::slugify;

#[test]
fn basic_slug() {
    assert_eq!(slugify("Hello World"), "hello-world");
}
