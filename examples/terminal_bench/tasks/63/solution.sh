#!/bin/bash
set -euo pipefail
cd /app
mkdir -p /tests
cp /inputs/golden.sql /tests/
cat > sol.sql <<'SQL'
WITH winners AS MATERIALIZED (
  SELECT s.wordid AS word_id, COUNT(DISTINCT s.synsetid) AS total_synsets,
         COUNT(*) AS total_senses, COUNT(DISTINCT y.domainid) AS distinct_domains,
         COUNT(DISTINCT y.posid) AS distinct_posids
  FROM senses s JOIN synsets y USING (synsetid)
  GROUP BY s.wordid
  HAVING total_synsets >= 2 AND distinct_domains >= 2
  ORDER BY total_senses DESC, total_synsets DESC, distinct_domains DESC, word_id
  LIMIT 500
), ranked AS (
  SELECT s.wordid, s.synsetid, COUNT(*) AS frequency,
         ROW_NUMBER() OVER (PARTITION BY s.wordid ORDER BY COUNT(*) DESC, s.synsetid) AS rn
  FROM senses s JOIN winners w ON w.word_id = s.wordid
  GROUP BY s.wordid, s.synsetid
)
SELECT t.word_id, w.word, t.total_synsets, t.total_senses, t.distinct_domains, t.distinct_posids,
       r.synsetid AS top_synsetid, r.frequency AS top_synset_sense_count
FROM words w JOIN winners t ON w.wordid = t.word_id
JOIN ranked r ON r.wordid = t.word_id AND r.rn = 1
ORDER BY t.total_senses DESC, t.total_synsets DESC, t.distinct_domains DESC, t.word_id;
SQL
python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
