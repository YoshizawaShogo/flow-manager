#!/usr/bin/env bash
# 2 つの C プログラムを組み合わせる。
#   words で文章全体と各行の単語数を数え、各行の単語数を stats に渡して集計する。
#
#   使い方: report.sh STATS WORDS TEXT
set -euo pipefail

stats=$1
words=$2
text=$3

echo "== whole text"
"$words" < "$text"
echo "top: $("$words" --top < "$text")"

echo "== words per line"
while IFS= read -r line; do
    printf '%s\n' "$line" | "$words" --words
done < "$text" | "$stats"
