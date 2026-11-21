/*
 * 標準入力の行数・単語数・文字数を出す。
 * `--words` なら単語数だけを数字 1 つで出す(ほかのプログラムに渡しやすいように)。
 */
#include <stdio.h>
#include <string.h>

#include "count.h"

int main(int argc, char **argv)
{
    int words_only = argc > 1 && strcmp(argv[1], "--words") == 0;
    struct counts c = count_stream(stdin);

    if (words_only) {
        printf("%zu\n", c.words);
    } else {
        printf("lines: %zu\n", c.lines);
        printf("words: %zu\n", c.words);
        printf("chars: %zu\n", c.chars);
    }
    return 0;
}
