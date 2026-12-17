use std::collections::HashMap;
use std::sync::OnceLock;

use crate::db::{EmbeddingConfig, KnowledgeChunk, RerankerConfig};
use crate::rag::{bytes_to_embedding, cosine_similarity, generate_embeddings_batch};
use crate::settings::{defaults, keys, SettingsManager};
use crate::{get_embedding_cache, DATABASE};
use crate::retry::with_retry;

use super::types::KnowledgeSearchResult;

static RERANK_HTTP_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

fn get_rerank_http_client() -> &'static reqwest::Client {
    RERANK_HTTP_CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .expect("Failed to create rerank HTTP client")
    })
}

/// Resolve embeddings for multiple queries at once: reuse cached embeddings
/// and send a single batched embedding request for cache misses.
async fn embed_queries(
    config: &EmbeddingConfig,
    queries: &[String],
) -> Result<Vec<Vec<f32>>, String> {
    let mut resolved: Vec<Option<Vec<f32>>> = vec![None; queries.len()];
    let mut missing_indices: Vec<usize> = Vec::new();
    let mut missing_texts: Vec<String> = Vec::new();

    {
        let mut cache = get_embedding_cache().lock().await;
        for (idx, text) in queries.iter().enumerate() {
            let cache_key = format!("{}::{}", config.model, text);
            if let Some(embedding) = cache.get(&cache_key) {
                resolved[idx] = Some(embedding);
            } else {
                missing_indices.push(idx);
                missing_texts.push(text.clone());
            }
        }
    }

    if !missing_texts.is_empty() {
        let config_for_retry = config.clone();
        let texts_for_retry = missing_texts.clone();
        let embeddings = with_retry(3, 500, || {
            let config = config_for_retry.clone();
            let texts = texts_for_retry.clone();
            async move {
                let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
                generate_embeddings_batch(&config, &refs).await
            }
        })
        .await?;

        if embeddings.len() != missing_texts.len() {
            return Err(format!(
                "Embedding 返回数量不匹配: 期望 {}，实际 {}",
                missing_texts.len(),
                embeddings.len()
            ));
        }

        let mut cache = get_embedding_cache().lock().await;
        for ((idx, text), embedding) in missing_indices
            .into_iter()
            .zip(missing_texts.into_iter())
            .zip(embeddings.into_iter())
        {
            cache.insert(format!("{}::{}", config.model, text), embedding.clone());
            resolved[idx] = Some(embedding);
        }
    }

    resolved
        .into_iter()
        .map(|embedding| embedding.ok_or_else(|| "No embedding returned".to_string()))
        .collect()
}

/// MMR (Maximal Marginal Relevance) selection
/// lambda: relevance vs diversity balance (higher = more relevance)
fn mmr_select(
    candidates: &[KnowledgeSearchResult],
    top_k: usize,
    lambda: f32,
    embeddings: &HashMap<&str, &[f32]>,
) -> Vec<KnowledgeSearchResult> {
    if candidates.is_empty() {
        return vec![];
    }
    let mut selected: Vec<usize> = Vec::new();
    let mut remaining: Vec<usize> = (0..candidates.len()).collect();

    while selected.len() < top_k && !remaining.is_empty() {
        let best = remaining.iter().copied().max_by(|&a, &b| {
            let rel_a = candidates[a].score;
            let rel_b = candidates[b].score;

            let div_a = if selected.is_empty() {
                0.0_f32
            } else {
                selected.iter().map(|&s| {
                    match (
                        embeddings.get(candidates[a].chunk_id.as_str()),
                        embeddings.get(candidates[s].chunk_id.as_str()),
                    ) {
                        (Some(&ea), Some(&es)) => cosine_similarity(ea, es),
                        _ => 0.0,
                    }
                }).fold(f32::NEG_INFINITY, f32::max)
            };

            let div_b = if selected.is_empty() {
                0.0_f32
            } else {
                selected.iter().map(|&s| {
                    match (
                        embeddings.get(candidates[b].chunk_id.as_str()),
                        embeddings.get(candidates[s].chunk_id.as_str()),
                    ) {
                        (Some(&eb), Some(&es)) => cosine_similarity(eb, es),
                        _ => 0.0,
                    }
                }).fold(f32::NEG_INFINITY, f32::max)
            };

            let score_a = lambda * rel_a - (1.0 - lambda) * div_a;
            let score_b = lambda * rel_b - (1.0 - lambda) * div_b;
            score_a.partial_cmp(&score_b).unwrap_or(std::cmp::Ordering::Equal)
        });

        if let Some(best_idx) = best {
            selected.push(best_idx);
            remaining.retain(|&x| x != best_idx);
        } else {
            break;
        }
    }

    selected.into_iter().map(|i| candidates[i].clone()).collect()
}

/// Tokenize text for BM25: CJK single chars + lowercase English words
fn tokenize(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut word = String::new();
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            word.push(ch.to_ascii_lowercase());
        } else {
            if !word.is_empty() {
                tokens.push(std::mem::take(&mut word));
            }
            if ch >= '\u{4E00}' && ch <= '\u{9FFF}'
                || ch >= '\u{3400}' && ch <= '\u{4DBF}'
                || ch >= '\u{F900}' && ch <= '\u{FAFF}'
            {
                tokens.push(ch.to_string());
            }
        }
    }
    if !word.is_empty() {
        tokens.push(word);
    }
    tokens
}

/// Pre-tokenized BM25 index shared by all queries in a batch.
struct Bm25Index {
    tf_maps: Vec<HashMap<String, u32>>,
    doc_lens: Vec<f32>,
    avg_dl: f32,
    doc_freqs: HashMap<String, u32>,
    doc_count: f32,
}

impl Bm25Index {
    fn build(chunks: &[KnowledgeChunk]) -> Self {
        let doc_count = chunks.len() as f32;
        let mut tf_maps = Vec::with_capacity(chunks.len());
        let mut doc_lens = Vec::with_capacity(chunks.len());
        let mut doc_freqs: HashMap<String, u32> = HashMap::new();
        let mut total_len = 0.0_f32;

        for chunk in chunks {
            let tokens = tokenize(&chunk.content);
            let token_count = tokens.len() as f32;
            total_len += token_count;
            doc_lens.push(token_count);

            let mut tf_map: HashMap<String, u32> = HashMap::new();
            for token in tokens {
                *tf_map.entry(token).or_default() += 1;
            }
            for token in tf_map.keys() {
                *doc_freqs.entry(token.clone()).or_default() += 1;
            }
            tf_maps.push(tf_map);
        }

        let avg_dl = if doc_count > 0.0 {
            total_len / doc_count
        } else {
            0.0
        };

        Self {
            tf_maps,
            doc_lens,
            avg_dl,
            doc_freqs,
            doc_count,
        }
    }

    fn search(&self, query: &str, top_k: usize) -> Vec<(f32, usize)> {
        let query_tokens = tokenize(query);
        if query_tokens.is_empty() || self.doc_count <= 0.0 {
            return vec![];
        }

        let n = self.doc_count;
        let k1: f32 = 1.2;
        let b: f32 = 0.75;

        let mut scored: Vec<(f32, usize)> = self
            .tf_maps
            .iter()
            .enumerate()
            .filter_map(|(i, tf_map)| {
                let dl = self.doc_lens[i];
                let mut score: f32 = 0.0;
                for qt in &query_tokens {
                    let tf = *tf_map.get(qt.as_str()).unwrap_or(&0) as f32;
                    let doc_freq = *self.doc_freqs.get(qt.as_str()).unwrap_or(&0) as f32;
                    if tf > 0.0 && doc_freq > 0.0 {
                        let idf = ((n - doc_freq + 0.5) / (doc_freq + 0.5) + 1.0).ln();
                        let tf_norm =
                            (tf * (k1 + 1.0)) / (tf + k1 * (1.0 - b + b * dl / self.avg_dl));
                        score += idf * tf_norm;
                    }
                }
                if score > 0.0 {
                    Some((score, i))
                } else {
                    None
                }
            })
            .collect();

        scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        scored.truncate(top_k);
        scored
    }
}

fn vector_norm(vector: &[f32]) -> f32 {
    vector.iter().map(|x| x * x).sum::<f32>().sqrt()
}

/// Chunks plus pre-decoded embeddings, norms and tokenized BM25 statistics,
/// shared across all queries in a batch.
struct PreparedSearchData {
    chunks: Vec<KnowledgeChunk>,
    embeddings: Vec<Option<Vec<f32>>>,
    norms: Vec<f32>,
    bm25: Bm25Index,
}

fn build_search_data(chunks: Vec<KnowledgeChunk>) -> PreparedSearchData {
    let bm25 = Bm25Index::build(&chunks);
    let mut embeddings = Vec::with_capacity(chunks.len());
    let mut norms = Vec::with_capacity(chunks.len());

    for chunk in &chunks {
        match chunk.embedding.as_ref() {
            Some(bytes) => {
                let embedding = bytes_to_embedding(bytes);
                norms.push(vector_norm(&embedding));
                embeddings.push(Some(embedding));
            }
            None => {
                norms.push(0.0);
                embeddings.push(None);
            }
        }
    }

    PreparedSearchData {
        chunks,
        embeddings,
        norms,
        bm25,
    }
}

fn vector_scores(
    prepared: &PreparedSearchData,
    query_embedding: &[f32],
    threshold: f32,
) -> Vec<(f32, usize)> {
    let query_norm = vector_norm(query_embedding);
    let mut scored: Vec<(f32, usize)> = prepared
        .chunks
        .iter()
        .enumerate()
        .filter_map(|(i, _chunk)| {
            let embedding = prepared.embeddings[i].as_ref()?;
            let doc_norm = prepared.norms[i];
            let score = if query_embedding.len() == embedding.len()
                && query_norm > 0.0
                && doc_norm > 0.0
            {
                let dot: f32 = query_embedding
                    .iter()
                    .zip(embedding.iter())
                    .map(|(x, y)| x * y)
                    .sum();
                dot / (query_norm * doc_norm)
            } else {
                0.0
            };
            if score >= threshold {
                Some((score, i))
            } else {
                None
            }
        })
        .collect();

    scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    scored
}

/// Reciprocal Rank Fusion: merge two ranked lists by chunk index
fn rrf_merge(
    vec_ranked: &[(f32, usize)],
    bm25_ranked: &[(f32, usize)],
    top_k: usize,
) -> Vec<usize> {
    let k: f32 = 60.0;
    let mut scores: HashMap<usize, f32> = HashMap::new();
    for (rank, &(_, idx)) in vec_ranked.iter().enumerate() {
        *scores.entry(idx).or_default() += 1.0 / (k + rank as f32 + 1.0);
    }
    for (rank, &(_, idx)) in bm25_ranked.iter().enumerate() {
        *scores.entry(idx).or_default() += 1.0 / (k + rank as f32 + 1.0);
    }
    let mut fused: Vec<(usize, f32)> = scores.into_iter().collect();
    fused.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    fused.truncate(top_k);
    fused.into_iter().map(|(idx, _)| idx).collect()
}

/// Deduplicate: keep at most max_per_note chunks per note
fn deduplicate_results(results: Vec<KnowledgeSearchResult>, max_per_note: usize) -> Vec<KnowledgeSearchResult> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    results
        .into_iter()
        .filter(|r| {
            let count = counts.entry(r.note_id.clone()).or_default();
            if *count < max_per_note {
                *count += 1;
                true
            } else {
                false
            }
        })
        .collect()
}

fn build_candidate_results(
    db: &crate::db::Database,
    prepared: &PreparedSearchData,
    query: &str,
    query_embedding: &[f32],
    top_k: usize,
    threshold: f32,
    note_titles: &mut HashMap<String, String>,
) -> Vec<KnowledgeSearchResult> {
    // Use a larger candidate pool to allow MMR selection and low-confidence expansion
    let candidate_top_k = top_k * 4;

    let mut vec_scored = vector_scores(prepared, query_embedding, threshold);

    // Low-confidence expansion: if top score is weak, double the candidate pool
    let effective_candidate_k = if vec_scored.first().map(|(s, _)| *s).unwrap_or(0.0) < 0.22 {
        candidate_top_k * 2
    } else {
        candidate_top_k
    };
    vec_scored.truncate(effective_candidate_k);

    let bm25_scored = prepared.bm25.search(query, effective_candidate_k);
    let merged_indices = rrf_merge(&vec_scored, &bm25_scored, effective_candidate_k);
    let vec_score_map: HashMap<usize, f32> = vec_scored.into_iter().map(|(s, i)| (i, s)).collect();

    let mut results = Vec::new();
    for idx in merged_indices {
        let chunk = &prepared.chunks[idx];
        let base_score = vec_score_map.get(&idx).copied().unwrap_or(0.0);

        let char_count = chunk.content.chars().count();
        let length_bonus: f32 = if char_count >= 80 && char_count <= 220 {
            0.05
        } else if char_count < 30 {
            -0.15
        } else {
            0.0
        };
        let score = (base_score + length_bonus).clamp(0.0, 1.0);

        let note_title = note_titles
            .entry(chunk.note_id.clone())
            .or_insert_with(|| {
                db.get_note_by_id(&chunk.note_id)
                    .ok()
                    .flatten()
                    .map(|note| note.title)
                    .unwrap_or_else(|| "未知笔记".to_string())
            })
            .clone();

        results.push(KnowledgeSearchResult {
            chunk_id: chunk.id.clone(),
            note_id: chunk.note_id.clone(),
            note_title,
            content: chunk.content.clone(),
            score,
        });
    }

    results
}

/// Search knowledge base for multiple queries in one batch.
/// Chunks, tokenized BM25 data and decoded embeddings are loaded/prepared once,
/// query embeddings are requested in a single batched API call, and rerank
/// requests run concurrently.
pub async fn search_batch(
    queries: &[String],
    top_k: Option<i32>,
) -> Result<Vec<Vec<KnowledgeSearchResult>>, String> {
    if queries.is_empty() {
        return Ok(Vec::new());
    }

    let db = DATABASE.get().ok_or("Database not initialized")?;

    let embedding_config = db
        .get_default_embedding_config()
        .map_err(|e| e.to_string())?
        .ok_or("Embedding 模型未配置，请在设置中配置 Embedding 模型并设为默认")?;

    let query_embeddings = embed_queries(&embedding_config, queries).await?;

    let chunks = db
        .get_all_knowledge_chunks_with_embeddings()
        .map_err(|e| e.to_string())?;

    if chunks.is_empty() {
        return Ok(vec![Vec::new(); queries.len()]);
    }

    let top_k = top_k
        .unwrap_or_else(|| SettingsManager::get_int(keys::RAG_TOP_K, defaults::RAG_TOP_K) as i32)
        .max(1) as usize;

    let threshold = SettingsManager::get_float(
        keys::RAG_SIMILARITY_THRESHOLD,
        defaults::RAG_SIMILARITY_THRESHOLD,
    );

    let prepared = build_search_data(chunks);

    let reranker_config = db.get_default_reranker_config().map_err(|e| e.to_string())?;
    let rerank_k = SettingsManager::get_int(keys::RAG_RERANK_K, defaults::RAG_RERANK_K);

    let mut note_titles: HashMap<String, String> = HashMap::new();
    let mut candidates_by_query = Vec::with_capacity(queries.len());
    for (query, query_embedding) in queries.iter().zip(query_embeddings.iter()) {
        candidates_by_query.push(build_candidate_results(
            db,
            &prepared,
            query,
            query_embedding,
            top_k,
            threshold,
            &mut note_titles,
        ));
    }

    let reranked_by_query = if let Some(config) = reranker_config.as_ref() {
        let futures = queries
            .iter()
            .zip(candidates_by_query.into_iter())
            .map(|(query, results)| {
                let config = config.clone();
                let query = query.clone();
                async move {
                    if results.is_empty() {
                        return results;
                    }
                    rerank_knowledge_results(&config, &query, results.clone(), rerank_k)
                        .await
                        .unwrap_or(results)
                }
            });
        futures::future::join_all(futures).await
    } else {
        candidates_by_query
    };

    // Build chunk_id -> embedding map for MMR (borrowed from prepared data)
    let embedding_map: HashMap<&str, &[f32]> = prepared
        .chunks
        .iter()
        .enumerate()
        .filter_map(|(i, chunk)| {
            prepared.embeddings[i]
                .as_deref()
                .map(|embedding| (chunk.id.as_str(), embedding))
        })
        .collect();

    let mut results_by_query = Vec::with_capacity(reranked_by_query.len());
    for results in reranked_by_query {
        // MMR selection for diversity (lambda=0.75: 75% relevance, 25% diversity)
        let selected = mmr_select(&results, top_k, 0.75, &embedding_map);
        // Deduplicate: max 3 chunks per note
        results_by_query.push(deduplicate_results(selected, 3));
    }

    Ok(results_by_query)
}

/// Search knowledge base using hybrid vector + BM25 search
pub async fn search(
    query: &str,
    top_k: Option<i32>,
) -> Result<Vec<KnowledgeSearchResult>, String> {
    let mut results = search_batch(&[query.to_string()], top_k).await?;
    Ok(results.pop().unwrap_or_default())
}

/// Rerank knowledge search results using reranker API
async fn rerank_knowledge_results(
    config: &RerankerConfig,
    query: &str,
    results: Vec<KnowledgeSearchResult>,
    top_k: usize,
) -> Result<Vec<KnowledgeSearchResult>, String> {
    if results.is_empty() {
        return Ok(results);
    }

    let client = get_rerank_http_client();

    let base_url = config.base_url.trim_end_matches('/');
    let api_url = format!("{}/rerank", base_url);

    let documents: Vec<&str> = results.iter().map(|r| r.content.as_str()).collect();

    let body = serde_json::json!({
        "model": config.model,
        "query": query,
        "documents": documents,
        "top_n": top_k.min(results.len())
    });

    let response = client
        .post(&api_url)
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {}", config.api_key))
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("Rerank request failed: {}", e))?;

    if !response.status().is_success() {
        return Ok(results);
    }

    let json: serde_json::Value = response.json().await.map_err(|e| e.to_string())?;

    let rerank_results = match json["results"].as_array() {
        Some(arr) => arr,
        None => return Ok(results),
    };

    let mut reranked = Vec::new();
    for item in rerank_results {
        if let Some(index) = item["index"].as_u64() {
            if let Some(result) = results.get(index as usize) {
                let mut r = result.clone();
                if let Some(score) = item["relevance_score"].as_f64() {
                    r.score = score as f32;
                }
                reranked.push(r);
            }
        }
    }

    Ok(reranked)
}
