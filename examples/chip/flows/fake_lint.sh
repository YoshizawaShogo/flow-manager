#!/bin/sh
# lint ツールの代わり: `-f 一覧` を受け取り、一覧に書かれた RTL から TODO を探す。
# 一覧の中の相対パスは、一覧のある場所から見る(本物の EDA ツールと同じ)。
list=$2
dir=$(dirname "$list")
sleep 2
for f in $(grep -v -e '^//' -e '^+' "$list"); do
    grep -n TODO "$dir/$f" | sed "s|^|$dir/$f:|" || true
done
