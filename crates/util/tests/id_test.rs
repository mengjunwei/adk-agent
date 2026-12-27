use util::id::{IdGenerator, UuidV7Generator, new_id};

#[test]
fn ids_are_time_ordered_and_unique() {
    let generator = UuidV7Generator;
    let a = generator.new_id();
    let b = generator.new_id();
    assert_ne!(a, b);
    assert!(b > a, "UUIDv7 必须时间有序（同进程单调）");
}

#[test]
fn convenience_fn_matches_version7() {
    let id = new_id();
    assert_eq!(id.get_version_num(), 7);
    assert_ne!(id.as_u128(), 0);
}
