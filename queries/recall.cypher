// Hybrid recall (T5.3, src/recall.rs): vector search, full-text search and a prerequisite walk
// over REQUIRES, ranked on relevance and structure, in one statement.
//
// Parameters:
//   $embedding   the search text's vector (a list of $dim floats), or null for no vector half
//                (`--embedder none`, another model, or the model failed): vector(null, ...) is
//                null and the vector SEARCH then finds nothing
//   $dim         the store's embedding dimension
//   $floor_cos   a vector hit counts only with a cosine above this (embed::Calibration)
//   $full_cos    a vector hit is fully relevant at this cosine
//   $terms       the keyword half's query (recall::content_terms, joined by spaces), or '' for
//                none; the full-text parser rejects '', so the half is skipped then
//   $term_list   the same terms as a list: plain lower-cased words, letters and digits only
//   $candidates  how many hits each half fetches
//   $min_relevance  a direct hit needs at least this relevance
//   $limit       how many direct hits seed the walk, and how many results come back
//   $depth       how many REQUIRES hops the walk takes, 0 to 4 (layers past 4 do not exist here)
//   $rrf_k       the reciprocal-rank constant (embed::RRF_K), for ordering equal relevance
//   $now         UTC timestamp: slips in the 30 days before it count as recent
//   $subject_id  one subject's id (#59), or null for every subject: both search halves
//                only return that subject's concepts (the walk then stays inside it,
//                because prerequisites never cross subjects)
//
// Relevance is absolute, not a rank: a weak match carries little relevance however it ranks.
//   vector     = clamp((cos - floor_cos) / (full_cos - floor_cos), 0, 1), 0 when not a vector hit
//   keyword    = share of the search terms found as whole words in the concept's name or
//                description, 0 when not a keyword hit
//   relevance  = 1 - (1 - vector) (1 - keyword)          (either half can carry it; both add)
// Direct hits are the concepts with relevance >= $min_relevance, best $limit by relevance (then
// fused reciprocal rank, then id).
//
// The walk is breadth-first and one layer per CALL, never a variable-length pattern: a
// `*1..N` walk enumerates paths (exponential on a diamond DAG), while each layer here expands
// only the edges out of its frontier and never revisits a concept (`visited`), so cycles cannot
// loop and the depth is the shortest hop count. A concept reached in a layer from several
// frontier entries keeps every direct hit they descend from (`roots`, in hit order) and the
// entry whose best hit ranked first (then the smaller via id) as `via`. Direct hits are never
// walked to again: they are reported as hits.
//
// Score (docs/graph-model.md, "Recall"):
//   need       = slipped 1.0, due 0.8, not_started 0.7, seen 0.6, practising 0.35, mastered 0
//   slips      = min(recent_slips, 3) / 3          (slips in the 30 days before $now)
//   load       = dependents / max dependents in the store (0 when no concept has any)
//   structure  = 0.5 need + 0.25 slips + 0.25 load                      (0..1)
//   anchor     = a hit's own relevance; for a walked concept, its best root's relevance
//   score      = 0.5 relevance + 0.5 anchor * structure
// Walk-only concepts have relevance 0, so they rank on structure alone (scaled by how relevant
// the hit they hang from is). Ties: score, then depth, then id.
//
// Before the per-concept slip count, candidates that cannot reach the top $limit are dropped:
// a candidate's score lies in [lb, lb + 0.125 anchor] (the slip part is all that is unknown),
// so any whose upper bound is below the $limit-th largest lower bound is out. Exact.

// Vector half: hits above the calibrated floor, best first (ties by id).
CALL {
  MATCH (v:Concept)
  SEARCH v IN (VECTOR INDEX concept_embedding FOR vector($embedding, $dim, FLOAT32) LIMIT $candidates)
    SCORE AS vs
  WITH v, 2.0 * vs - 1.0 AS cos
  WHERE cos > $floor_cos AND v.retired_at IS NULL
    AND ($subject_id IS NULL OR EXISTS { (v)-[:IN_SUBJECT]->(:Subject {id: $subject_id}) })
  WITH v, cos ORDER BY cos DESC, v.id
  RETURN collect({id: v.id, name: v.name, cos: cos}) AS vec
}
// Keyword half: BM25 over name and description, skipped when there are no terms.
CALL {
  WITH $terms AS t
  WITH t WHERE t <> ''
  MATCH (k:Concept)
  SEARCH k IN (FULLTEXT INDEX concept_text FOR t LIMIT $candidates) SCORE AS ks
  WHERE k.retired_at IS NULL
    AND ($subject_id IS NULL OR EXISTS { (k)-[:IN_SUBJECT]->(:Subject {id: $subject_id}) })
  WITH k, ks ORDER BY ks DESC, k.id
  RETURN collect({id: k.id, name: k.name, bm25: ks,
                  text: toLower(k.name + ' ' + coalesce(k.description, ''))}) AS kw
}
// Both halves' signals, fused per concept.
WITH [i IN range(0, size(vec) - 1) |
        {id: vec[i].id, name: vec[i].name, rrf: 1.0 / ($rrf_k + i + 1), cos: vec[i].cos,
         bm25: null, terms: null,
         v: CASE WHEN vec[i].cos >= $full_cos THEN 1.0
                 ELSE (vec[i].cos - $floor_cos) / ($full_cos - $floor_cos) END,
         k: 0.0}]
   + [i IN range(0, size(kw) - 1) |
        {id: kw[i].id, name: kw[i].name, rrf: 1.0 / ($rrf_k + i + 1), cos: null,
         bm25: kw[i].bm25,
         terms: size([t IN $term_list WHERE kw[i].text =~ ('(?s).*\\b' + t + '\\b.*')]),
         v: 0.0,
         k: toFloat(size([t IN $term_list WHERE kw[i].text =~ ('(?s).*\\b' + t + '\\b.*')]))
            / toFloat(size($term_list))}] AS parts
UNWIND parts AS p
WITH p.id AS id, head(collect(p.name)) AS name, sum(p.rrf) AS rrf, max(p.cos) AS cos,
     max(p.bm25) AS bm25, max(p.terms) AS terms, max(p.v) AS v, max(p.k) AS k
WITH id, name, rrf, cos, bm25, terms, v, k, 1.0 - (1.0 - v) * (1.0 - k) AS relevance
WHERE relevance >= $min_relevance
WITH id, name, rrf, cos, bm25, terms, v, k, relevance
ORDER BY relevance DESC, rrf DESC, id
WITH collect({id: id, name: name, rrf: rrf, cos: cos, bm25: bm25, terms: terms, v: v, k: k,
              relevance: relevance})[0..$limit] AS hits
WITH hits, [h IN hits | h.id] AS visited0,
     [i IN range(0, size(hits) - 1) |
        {id: hits[i].id, name: hits[i].name, roots: [hits[i].id], rank: i}] AS f0
// Layer 1.
CALL (f0, visited0) {
  UNWIND f0 AS f
  WITH f WHERE $depth >= 1
  MATCH (a:Concept {id: f.id})-[:REQUIRES]->(b:Concept)
  WHERE NOT b.id IN visited0 AND b.retired_at IS NULL
  WITH b, f ORDER BY b.id, f.rank, f.id
  WITH b, collect(f) AS fs
  RETURN collect({id: b.id, name: b.name, rank: fs[0].rank, via: fs[0].id, via_name: fs[0].name,
                  roots: reduce(acc = [], x IN fs | acc + [r IN x.roots WHERE NOT r IN acc]),
                  depth: 1}) AS f1
}
WITH hits, f1, visited0 + [x IN f1 | x.id] AS visited1
// Layer 2.
CALL (f1, visited1) {
  UNWIND f1 AS f
  WITH f WHERE $depth >= 2
  MATCH (a:Concept {id: f.id})-[:REQUIRES]->(b:Concept)
  WHERE NOT b.id IN visited1 AND b.retired_at IS NULL
  WITH b, f ORDER BY b.id, f.rank, f.id
  WITH b, collect(f) AS fs
  RETURN collect({id: b.id, name: b.name, rank: fs[0].rank, via: fs[0].id, via_name: fs[0].name,
                  roots: reduce(acc = [], x IN fs | acc + [r IN x.roots WHERE NOT r IN acc]),
                  depth: 2}) AS f2
}
WITH hits, f1, f2, visited1 + [x IN f2 | x.id] AS visited2
// Layer 3.
CALL (f2, visited2) {
  UNWIND f2 AS f
  WITH f WHERE $depth >= 3
  MATCH (a:Concept {id: f.id})-[:REQUIRES]->(b:Concept)
  WHERE NOT b.id IN visited2 AND b.retired_at IS NULL
  WITH b, f ORDER BY b.id, f.rank, f.id
  WITH b, collect(f) AS fs
  RETURN collect({id: b.id, name: b.name, rank: fs[0].rank, via: fs[0].id, via_name: fs[0].name,
                  roots: reduce(acc = [], x IN fs | acc + [r IN x.roots WHERE NOT r IN acc]),
                  depth: 3}) AS f3
}
WITH hits, f1, f2, f3, visited2 + [x IN f3 | x.id] AS visited3
// Layer 4.
CALL (f3, visited3) {
  UNWIND f3 AS f
  WITH f WHERE $depth >= 4
  MATCH (a:Concept {id: f.id})-[:REQUIRES]->(b:Concept)
  WHERE NOT b.id IN visited3 AND b.retired_at IS NULL
  WITH b, f ORDER BY b.id, f.rank, f.id
  WITH b, collect(f) AS fs
  RETURN collect({id: b.id, name: b.name, rank: fs[0].rank, via: fs[0].id, via_name: fs[0].name,
                  roots: reduce(acc = [], x IN fs | acc + [r IN x.roots WHERE NOT r IN acc]),
                  depth: 4}) AS f4
}
// The largest dependents count in the store (one property read per concept).
CALL {
  MATCH (x:Concept)
  WHERE x.retired_at IS NULL
  RETURN max(x.dependents) AS max_dependents
}
WITH max_dependents,
     [h IN hits | {id: h.id, relevance: h.relevance, anchor: h.relevance, cos: h.cos,
                   bm25: h.bm25, terms: h.terms, v: h.v, k: h.k, depth: 0, roots: [],
                   via: null, via_name: null}]
   + [w IN f1 + f2 + f3 + f4 |
        {id: w.id, relevance: 0.0,
         anchor: head([h IN hits WHERE h.id IN w.roots | h.relevance]),
         cos: null, bm25: null, terms: null, v: 0.0, k: 0.0, depth: w.depth,
         roots: [h IN hits WHERE h.id IN w.roots | {id: h.id, name: h.name}],
         via: w.via, via_name: w.via_name}] AS candidates
UNWIND candidates AS r
MATCH (c:Concept {id: r.id})
WHERE c.retired_at IS NULL
WITH r, c,
     CASE c.status
       WHEN 'slipped' THEN 1.0
       WHEN 'due' THEN 0.8
       WHEN 'not_started' THEN 0.7
       WHEN 'seen' THEN 0.6
       WHEN 'practising' THEN 0.35
       ELSE 0.0
     END AS need,
     CASE WHEN coalesce(max_dependents, 0) > 0
          THEN toFloat(c.dependents) / toFloat(max_dependents) ELSE 0.0 END AS load
WITH r, c, need, load,
     0.5 * r.relevance + 0.5 * r.anchor * (0.5 * need + 0.25 * load) AS lb
// Prune: drop what cannot reach the top $limit, before the slip counts.
WITH collect({r: r, c: c, need: need, load: load, lb: lb, ub: lb + 0.125 * r.anchor}) AS cs
CALL (cs) {
  UNWIND cs AS x
  WITH x.lb AS lb ORDER BY lb DESC
  RETURN collect(lb) AS lbs
}
WITH cs, CASE WHEN size(lbs) >= $limit THEN lbs[$limit - 1] ELSE -1.0 END AS bar
UNWIND cs AS x
WITH x WHERE x.ub >= bar
WITH x.r AS r, x.c AS c, x.need AS need, x.load AS load
WITH r, c, need, load,
     COUNT { (m:MasteryChange)-[:OF]->(c)
             WHERE m.to = 'slipped' AND m.at >= datetime($now) - duration({days: 30}) } AS recent_slips
WITH r, c, need, load, recent_slips,
     CASE WHEN recent_slips >= 3 THEN 1.0 ELSE toFloat(recent_slips) / 3.0 END AS slip_signal
WITH r, c, need, load, recent_slips, slip_signal,
     0.5 * need + 0.25 * slip_signal + 0.25 * load AS structure
WITH r, c, need, load, recent_slips, slip_signal, structure,
     0.5 * r.relevance + 0.5 * r.anchor * structure AS score
ORDER BY score DESC, r.depth ASC, c.id ASC
LIMIT $limit
RETURN c.id AS id, c.name AS name, c.description AS description, c.status AS status,
       c.dependents AS dependents, recent_slips, r.depth AS depth,
       r.roots AS prerequisite_of, r.via AS via, r.via_name AS via_name,
       r.cos AS cosine, r.v AS vector_signal, r.bm25 AS keyword_score,
       r.terms AS matched_terms, r.k AS keyword_signal,
       need, slip_signal, load, structure, r.relevance AS relevance, r.anchor AS anchor, score
