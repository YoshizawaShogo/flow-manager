#!/usr/bin/env bash
# ブランチとマージを試すためのブランチを 3 つ作り、それぞれに小さな変更を入れておく。
#
#   strict_numbers  common        共通ライブラリの修正。本体へのマージを依頼済み
#   add_range       stats         集計に range の行を足す。common/numbers.c も変えているので、
#                                 strict_numbers とはぶつかる(どちらを採るかを選ぶ例)
#   more_words      words.analyze 語の表を大きくする。どれともぶつからない
#
# 先に `fm run` で本体を一度ビルドしておくと、ブランチはその結果を引き継ぐ。
# 見るには `fm tui` の左上の Branches(b)か、そこから開く GUI(g)の Branches。
# 消すには `fm branch delete NAME`。すでにあるブランチには触らない。
set -euo pipefail
cd "$(dirname "$0")/.."

# 作ったら 0、もうあれば 1。
create() {
    if [ -e ".fm/branches/$1" ]; then
        echo "$1 already exists; left as it is"
        return 1
    fi
    fm branch create "$1" "$2"
}

fm build

if create strict_numbers common; then
    b=.fm/branches/strict_numbers
    sed -i -e 's|^#include <stdlib.h>|#include <math.h>\n#include <stdlib.h>|' \
        -e "s/|| \*end != '\\\\0'/|| *end != '\\\\0' || !isfinite(x)/" "$b/common/numbers.c"
    fm -C "$b" merge request -m "reject inf and nan"
fi

if create add_range stats; then
    b=.fm/branches/add_range
    sed -i 's|^    printf("max: .*|&\n    printf("range: %g\\n", s.max - s.min);|' "$b/stats/main.c"
    sed -i 's|^    char \*end;|    char *end; /* the first character that is not part of the number */|' "$b/common/numbers.c"
fi

if create more_words words.analyze; then
    b=.fm/branches/more_words
    sed -i 's|^#define MAX_WORDS 1024|#define MAX_WORDS 4096|' "$b/words/freq.c"
fi

fm branch list
