use pixy_schema::Value;
use pixy_schema::resolver::{DEFAULT_BASE, Draft, Resolver, ResolverOptions, UnresolvedRefs};
use serde_json::json;

#[test]
fn resources_anchors_and_pointers_keep_the_reached_base() {
    let root = Value::from(json!({
        "$id":"https://example.com/entry.json",
        "$defs":{"child/~":{"$id":"nested/child.json","$dynamicAnchor":"node","type":"integer"}},
        "const":{"$id":"unindexed"}
    }));
    let registered = Value::from(json!({"$anchor":"other","type":"string"}));
    let mut resolver = Resolver::new(
        &root,
        ResolverOptions {
            schemas: vec![("https://example.com/other.json", &registered)],
            ..Default::default()
        },
    );
    let base = resolver.base_for(&root, DEFAULT_BASE);
    assert_eq!(base, "https://example.com/entry.json");

    let pointer = resolver
        .resolve("#/$defs/child~1~0", &base)
        .expect("pointer");
    assert_eq!(pointer.base, "https://example.com/nested/child.json");
    let anchor = resolver
        .resolve("nested/child.json#n%6Fde", &base)
        .expect("anchor");
    assert!(std::ptr::eq(pointer.node.as_ref(), anchor.node.as_ref()));
    let dynamic = resolver.dynamic_anchors()["https://example.com/nested/child.json#node"];
    assert!(std::ptr::eq(dynamic, anchor.node.as_ref()));
    assert!(resolver.is_resource(dynamic, &anchor.base));
    assert!(resolver.resolve("unindexed", &base).is_err());
    assert!(std::ptr::eq(
        resolver
            .resolve("other.json#other", &base)
            .expect("registered anchor")
            .node
            .as_ref(),
        &registered
    ));
}

#[test]
fn draft_seven_ignores_ids_beside_refs_and_can_reject_unresolved_refs() {
    let root = Value::from(json!({
        "$id":"https://example.com/entry.json",
        "definitions":{
          "legacy":{"$id":"#legacy","type":"string"},
          "sibling":{"$id":"missing.json","$ref":"#legacy"}
        }
    }));
    let mut resolver = Resolver::new(
        &root,
        ResolverOptions {
            draft: Draft::Draft7,
            unresolved_refs: UnresolvedRefs::Reject,
            ..Default::default()
        },
    );
    let base = resolver.base_for(&root, DEFAULT_BASE);
    assert!(
        resolver
            .resolve("#legacy", &base)
            .expect("draft 7 anchor")
            .node
            .own("type")
            .is_some()
    );
    let rejected = resolver
        .resolve("missing.json", &base)
        .expect("false schema");
    assert!(matches!(rejected.node.as_ref(), Value::Bool(false)));
    assert!(resolver.is_unresolved("missing.json", &base));
    assert!(matches!(
        resolver
            .resolve("#%zz", &base)
            .expect("false schema")
            .node
            .as_ref(),
        Value::Bool(false)
    ));
}
