// chip の RTL のファイル一覧(EDA ツールに -f で渡す、よくある形)。
// fm はこの中から実在するファイルを拾い、どれかが変われば lint を再実行する。
+incdir+.
+define+WIDTH=8
alu.v
fpu.v
top.v
