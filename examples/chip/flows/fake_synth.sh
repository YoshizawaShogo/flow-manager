#!/bin/sh
# 合成ツールの代わり: 少し待ってから、RTL の行数を「ネットリスト」として書く。
# fpu は周波数が高いとタイミング違反(ERROR)をログに出す。
module=$1 rtl=$2 freq=$3 effort=$4 net=$5
# 重いジョブのふり: effort が高いほど時間がかかる。
case $effort in low) sleep 3 ;; high) sleep 9 ;; *) sleep 6 ;; esac
echo "synthesizing $module at $freq MHz (effort $effort)"
wc -l < "$rtl" > "$net"
if [ "$module" = fpu ] && [ "$freq" -gt 400 ]; then
    echo "ERROR timing $module: slack -0.12ns"
fi
echo "done"
