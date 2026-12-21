use module_builtin::registry;

#[test]
fn registers_all_official_resource_conventions() {
    let registry = registry();
    let providers: Vec<_> = registry.iter().collect();

    assert_eq!(providers.len(), 4);
    let conventions: Vec<_> = providers
        .iter()
        .map(|provider| {
            (
                provider.resource_type().to_string(),
                provider.default_root(),
            )
        })
        .collect();
    assert_eq!(
        conventions,
        vec![
            ("models".to_owned(), "models"),
            ("skills".to_owned(), "skills"),
            ("prompts".to_owned(), "prompts"),
            ("mcp".to_owned(), "mcp"),
        ]
    );
}

#[test]
fn does_not_register_future_extension_resources() {
    let registry = registry();
    assert!(
        registry
            .iter()
            .all(|provider| !matches!(provider.default_root(), "scripts" | "assets"))
    );
}
