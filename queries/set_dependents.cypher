// Stores recomputed dependents counts. $rows is a list of {id, dependents}. Returns how many
// concepts were updated; Rust refuses the whole change (and rolls it back) unless that is every
// row.
UNWIND $rows AS row
MATCH (c:Concept {id: row.id})
SET c.dependents = row.dependents
RETURN count(c) AS updated
