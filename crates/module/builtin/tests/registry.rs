use module_builtin::registry;

#[test]
fn registers_all_official_resource_conventions() {
    let registry = registry();
    let providers: Vec<_> = registry.iter().collect();

    assert_eq!(providers.len(), 4);
    let conventions: Vec<_> = providers
        .iter()
        .map(|provider| (provider.resource_type(), provider.default_root()))
        .collect();
    assert_eq!(
        conventions,
        vec![
            ("models", "models"),
            ("skills", "skills"),
            ("prompts", "prompts"),
            ("mcp", "mcp"),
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
