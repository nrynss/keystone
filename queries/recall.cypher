// Hybrid recall (T5.3, src/recall.rs): vector search, full-text search and a prerequisite walk
// over REQUIRES, ranked half on structure and half on relevance, in one statement.
//
// Parameters:
//   $embedding   the search text's vector (a list of $dim floats), or null for no vector half
//                (`--embedder none`, or the model failed): vector(null, ...) is null and the
//                vector SEARCH then finds nothing
//   $dim         the store's embedding dimension
//   $terms       the keyword half's query (embed::keyword_query: plain lower-cased words), or ''
//                for none; the full-text parser rejects '', so the half is skipped then
//   $candidates  how many hits each half fetches
//   $min_similarity  a vector hit must score above this ((1 + cos) / 2; 0.5 is orthogonal), so
//                the nearest-k scan does not make every concept of a small store a hit
//   $limit       how many fused hits seed the walk, and how many results come back
//   $depth       how many REQUIRES hops the walk takes, 0 to 4 (layers past 4 do not exist here)
//   $rrf_k       the reciprocal-rank constant (embed::RRF_K)
//   $now         UTC timestamp: slips in the 30 days before it count as recent
//
// The walk is breadth-first and one layer per CALL, never a variable-length pattern: a
// `*1..N` walk enumerates paths (exponential on a diamond DAG), while each layer here expands
// only the edges out of its frontier and never revisits a concept (`visited`), so the cost is
// the edges of the reachable subgraph, cycles cannot loop, and the depth is the shortest hop
// count. A concept reached in a layer from several frontier entries keeps the entry whose
// direct hit ranked best (then the smaller via id), so `prerequisite_of` and `via` are
// deterministic. Direct hits are never walked to again: they are reported as hits.
//
// Score (docs/graph-model.md, "Recall"):
//   need       = slipped 1.0, due 0.8, not_started 0.7, seen 0.6, practising 0.35, mastered 0
//   slips      = min(recent_slips, 3) / 3          (slips in the 30 days before $now)
//   load       = dependents / max dependents in the store (0 when no concept has any)
//   structure  = 0.5 need + 0.25 slips + 0.25 load                      (0..1)
//   relevance  = rrf / rrf of the best hit (1 for the best hit), 0 for walk-only concepts
//   score      = 0.5 structure + 0.5 relevance
// Ties: score, then depth, then id.

// Vector half: the nearest concepts above the similarity floor, best first (ties by id).
CALL {
  MATCH (v:Concept)
  SEARCH v IN (VECTOR INDEX concept_embedding FOR vector($embedding, $dim, FLOAT32) LIMIT $candidates)
    SCORE AS vs
  WITH v, vs WHERE vs > $min_similarity
  WITH v, vs ORDER BY vs DESC, v.id
  RETURN collect({id: v.id, similarity: vs}) AS vec
}
// Keyword half: BM25 over name and description, skipped when there are no terms.
CALL {
  WITH $terms AS t
  WITH t WHERE t <> ''
  MATCH (k:Concept)
  SEARCH k IN (FULLTEXT INDEX concept_text FOR t LIMIT $candidates) SCORE AS ks
  WITH k, ks ORDER BY ks DESC, k.id
  RETURN collect({id: k.id, bm25: ks}) AS kw
}
// Reciprocal-rank fusion: 1 / (rrf_k + rank) from each half that found the concept.
WITH [i IN range(0, size(vec) - 1) |
        {id: vec[i].id, rrf: 1.0 / ($rrf_k + i + 1), similarity: vec[i].similarity, bm25: null}]
   + [i IN range(0, size(kw) - 1) |
        {id: kw[i].id, rrf: 1.0 / ($rrf_k + i + 1), similarity: null, bm25: kw[i].bm25}] AS parts
UNWIND parts AS p
WITH p.id AS id, sum(p.rrf) AS rrf, max(p.similarity) AS similarity, max(p.bm25) AS bm25
ORDER BY rrf DESC, id
WITH collect({id: id, rrf: rrf, similarity: similarity, bm25: bm25})[0..$limit] AS hits
WITH hits, [h IN hits | h.id] AS visited0,
     [i IN range(0, size(hits) - 1) | {id: hits[i].id, root: hits[i].id, rank: i}] AS f0
// Layer 1.
CALL (f0, visited0) {
  UNWIND f0 AS f
  WITH f WHERE $depth >= 1
  MATCH (a:Concept {id: f.id})-[:REQUIRES]->(b:Concept)
  WHERE NOT b.id IN visited0
  WITH b, f ORDER BY b.id, f.rank, f.id
  WITH b, collect(f)[0] AS best
  RETURN collect({id: b.id, root: best.root, rank: best.rank, via: best.id, depth: 1}) AS f1
}
WITH hits, f1, visited0 + [x IN f1 | x.id] AS visited1
// Layer 2.
CALL (f1, visited1) {
  UNWIND f1 AS f
  WITH f WHERE $depth >= 2
  MATCH (a:Concept {id: f.id})-[:REQUIRES]->(b:Concept)
  WHERE NOT b.id IN visited1
  WITH b, f ORDER BY b.id, f.rank, f.id
  WITH b, collect(f)[0] AS best
  RETURN collect({id: b.id, root: best.root, rank: best.rank, via: best.id, depth: 2}) AS f2
}
WITH hits, f1, f2, visited1 + [x IN f2 | x.id] AS visited2
// Layer 3.
CALL (f2, visited2) {
  UNWIND f2 AS f
  WITH f WHERE $depth >= 3
  MATCH (a:Concept {id: f.id})-[:REQUIRES]->(b:Concept)
  WHERE NOT b.id IN visited2
  WITH b, f ORDER BY b.id, f.rank, f.id
  WITH b, collect(f)[0] AS best
  RETURN collect({id: b.id, root: best.root, rank: best.rank, via: best.id, depth: 3}) AS f3
}
WITH hits, f1, f2, f3, visited2 + [x IN f3 | x.id] AS visited3
// Layer 4.
CALL (f3, visited3) {
  UNWIND f3 AS f
  WITH f WHERE $depth >= 4
  MATCH (a:Concept {id: f.id})-[:REQUIRES]->(b:Concept)
  WHERE NOT b.id IN visited3
  WITH b, f ORDER BY b.id, f.rank, f.id
  WITH b, collect(f)[0] AS best
  RETURN collect({id: b.id, root: best.root, rank: best.rank, via: best.id, depth: 4}) AS f4
}
// Structure signals, from the graph: the largest dependents count in the store.
CALL {
  MATCH (x:Concept)
  RETURN max(x.dependents) AS max_dependents
}
WITH hits, max_dependents,
     CASE WHEN size(hits) = 0 THEN 1.0 ELSE hits[0].rrf END AS top,
     [h IN hits | {id: h.id, rrf: h.rrf, similarity: h.similarity, bm25: h.bm25,
                   depth: 0, root: null, via: null}]
   + [w IN f1 + f2 + f3 + f4 | {id: w.id, rrf: 0.0, similarity: null, bm25: null,
                                depth: w.depth, root: w.root, via: w.via}] AS candidates
UNWIND candidates AS r
MATCH (c:Concept {id: r.id})
OPTIONAL MATCH (root:Concept {id: r.root})
OPTIONAL MATCH (via:Concept {id: r.via})
WITH r, c, root, via, top, max_dependents,
     COUNT { (m:MasteryChange)-[:OF]->(c)
             WHERE m.to = 'slipped' AND m.at >= datetime($now) - duration({days: 30}) } AS recent_slips
WITH r, c, root, via, recent_slips,
     CASE c.status
       WHEN 'slipped' THEN 1.0
       WHEN 'due' THEN 0.8
       WHEN 'not_started' THEN 0.7
       WHEN 'seen' THEN 0.6
       WHEN 'practising' THEN 0.35
       ELSE 0.0
     END AS need,
     CASE WHEN recent_slips >= 3 THEN 1.0 ELSE toFloat(recent_slips) / 3.0 END AS slip_signal,
     CASE WHEN coalesce(max_dependents, 0) > 0
          THEN toFloat(c.dependents) / toFloat(max_dependents) ELSE 0.0 END AS load,
     r.rrf / top AS relevance
WITH r, c, root, via, recent_slips, need, slip_signal, load, relevance,
     0.5 * need + 0.25 * slip_signal + 0.25 * load AS structure
WITH r, c, root, via, recent_slips, need, slip_signal, load, relevance, structure,
     0.5 * structure + 0.5 * relevance AS score
ORDER BY score DESC, r.depth ASC, c.id ASC
LIMIT $limit
RETURN c.id AS id, c.name AS name, c.description AS description, c.status AS status,
       c.dependents AS dependents, recent_slips, r.depth AS depth,
       root.id AS prerequisite_of, root.name AS prerequisite_of_name,
       via.id AS via, via.name AS via_name,
       r.similarity AS similarity, r.bm25 AS keyword_score,
       need, slip_signal, load, relevance, structure, score
