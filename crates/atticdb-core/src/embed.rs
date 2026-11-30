//! The model behind hybrid search (D119).

/// Turns text into a vector for hybrid search. Set it in [`crate::EngineOptions::embedder`].
///
/// The engine calls it off the write path: from the vector index builder, and once per
/// hybrid search for the query. It must be deterministic. The same id and text must give the
/// same vector, because a saved index is reused across restarts.
pub trait Embedder: Send + Sync + std::fmt::Debug {
    /// Names the model and its weights. The saved vector index records it. A different id
    /// rebuilds the index from the tape.
    fn id(&self) -> &str;
    /// The length of every vector [`Embedder::embed`] returns, at least 1.
    fn dim(&self) -> usize;
    /// 1 vector of [`Embedder::dim`] values for `text`. It needn't be unit length. All zeros
    /// means the model knows no word of the text, and the record isn't indexed.
    fn embed(&self, text: &str) -> Vec<f32>;
}
