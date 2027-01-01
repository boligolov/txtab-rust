#!/usr/bin/env bash
# Does a built program work here? scripts/smoke.sh path/to/txtab
set -euo pipefail

txtab=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
cd "$dir"

"$txtab" --version
printf 'id,amount,customer\n1,500.00,"Smith, Ann"\n2,,Bob\n' > orders.csv
"$txtab" describe orders.csv
"$txtab" pack orders.csv -o shop.txtab.zip
"$txtab" verify shop.txtab.zip
"$txtab" restore shop.txtab.zip sqlite:shop.db
"$txtab" dump sqlite:shop.db -o copy.txtab
"$txtab" verify copy.txtab
"$txtab" extract shop.txtab.zip -o back
diff orders.csv <(tr -d '\r' < back/orders.csv)
"$txtab" ddl postgres copy.txtab > shop.sql
grep -q 'create table' shop.sql
echo "works"
