pub fn registry() -> module::ResourceRegistry {
    let mut registry = module::ResourceRegistry::new();
    for provider in [
        module_models::provider(),
        module_skills::provider(),
        module_prompts::provider(),
        module_mcp::provider(),
    ] {
        registry
            .register(provider)
            .expect("built-in resource providers must have unique types and roots");
    }
    registry
}
