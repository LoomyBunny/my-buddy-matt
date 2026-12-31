pub const EMBEDDING_DIMENSIONS: usize = 1280;

pub fn embedding_bytes(values: &[f32]) -> Vec<u8> {
    assert!(values.len() <= EMBEDDING_DIMENSIONS);
    let mut embedding = vec![0.0; EMBEDDING_DIMENSIONS];
    embedding[..values.len()].copy_from_slice(values);
    embedding
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

pub fn embedding_provenance(model_sha256: &str) -> String {
    serde_json::json!({"models": {"embedding": {"sha256": model_sha256}}}).to_string()
}
