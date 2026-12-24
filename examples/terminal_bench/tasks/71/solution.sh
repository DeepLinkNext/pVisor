#!/bin/bash
set -euo pipefail
cd /app
cat > solution.sparql <<'SPARQL'
PREFIX uni: <http://university.org/ontology/>
PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
SELECT ?professorName (GROUP_CONCAT(DISTINCT ?country; separator=", ") AS ?countries)
WHERE {
  ?professor a uni:Person ; uni:hasName ?professorName ; uni:role ?role ;
             uni:worksIn/uni:belongsTo/uni:locatedInCountry ?country ;
             uni:worksIn ?department .
  FILTER(STRSTARTS(STR(?role), "Professor of "))
  FILTER EXISTS {
    ?professor uni:worksIn/uni:belongsTo/uni:locatedInCountry ?eu .
    FILTER(?eu IN ("AT","BE","BG","HR","CY","CZ","DK","EE","FI","FR","DE","GR","HU",
                   "IE","IT","LV","LT","LU","MT","NL","PL","PT","RO","SK","SI","ES","SE"))
  }
  {
    SELECT ?department WHERE {
      ?student uni:role "Student" ; uni:isEnrolledIn/uni:isTaughtIn ?department ;
               uni:hasEnrollmentDate ?start .
      OPTIONAL { ?student uni:hasGraduationDate ?end }
      FILTER(?start <= "2025-08-16"^^xsd:date && (!BOUND(?end) || ?end > "2025-08-16"^^xsd:date))
    }
    GROUP BY ?department
    HAVING(COUNT(DISTINCT ?student) > 10)
  }
}
GROUP BY ?professorName
SPARQL
/opt/query/bin/python -I - <<'PY'
import json
from pathlib import Path
from rdflib import Graph

graph = Graph().parse("university_graph.ttl", format="ttl")
rows = graph.query(Path("solution.sparql").read_text())
result = sorted((str(row.professorName), sorted(str(row.countries).split(", "))) for row in rows)
Path("professors.json").write_text(json.dumps(result, indent=2) + "\n")
PY
mkdir -p /tests
cp /inputs/university_graph_test.ttl /tests/
/opt/query/bin/python -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
