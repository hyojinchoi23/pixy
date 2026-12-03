use pixy_core::core::provider_matching::find_matching_providers;

#[derive(Debug, PartialEq)]
struct Provider {
    id: &'static str,
    name: &'static str,
    auth_type: &'static str,
}

fn providers() -> Vec<Provider> {
    vec![
        Provider {
            id: "first",
            name: "Shared Name",
            auth_type: "oauth",
        },
        Provider {
            id: "first",
            name: "Shared Name",
            auth_type: "api_key",
        },
        Provider {
            id: "other",
            name: "FIRST",
            auth_type: "api_key",
        },
        Provider {
            id: "second",
            name: "Second Provider",
            auth_type: "oauth",
        },
    ]
}

fn find<'a>(providers: &'a [Provider], reference: &str) -> Vec<&'a Provider> {
    find_matching_providers(providers, reference, |p| p.id, |p| p.name)
}

#[test]
fn matches_ids_and_display_names_case_insensitively_with_surrounding_whitespace() {
    let providers = providers();
    assert_eq!(find(&providers, "  sEcOnD  "), vec![&providers[3]]);
    assert_eq!(find(&providers, "\tSECOND PROVIDER\n"), vec![&providers[3]]);
}

#[test]
fn keeps_all_matching_providers_and_auth_methods_in_input_order() {
    let providers = providers();
    let matched = find(&providers, "first");
    assert_eq!(matched, providers[..3].iter().collect::<Vec<_>>());
    assert!(std::ptr::eq(matched[0], &providers[0]));
    assert_eq!(matched[1].auth_type, "api_key");
    assert_eq!(
        find(&providers, "shared name"),
        providers[..2].iter().collect::<Vec<_>>()
    );
}

#[test]
fn does_not_fuzzy_match_unknown_or_partial_references() {
    let providers = providers();
    assert!(find(&providers, "unknown").is_empty());
    assert!(find(&providers, "sec").is_empty());
    assert!(find(&[], "first").is_empty());
}

#[test]
fn never_matches_an_empty_reference_even_against_empty_display_names() {
    let unnamed = [Provider {
        id: "unnamed",
        name: "",
        auth_type: "api_key",
    }];
    assert!(find(&unnamed, "").is_empty());
    assert!(find(&providers(), " \t ").is_empty());
}
