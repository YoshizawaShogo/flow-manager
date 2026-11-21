/*
 * 標準入力の文章を数える。
 *   (引数なし)  行数・単語数・文字数
 *   --words     単語数だけを数字 1 つで(ほかのプログラムに渡しやすいように)
 *   --top       いちばん多い語と、その回数
 */
#include <stdio.h>
#include <string.h>

#include "count.h"
#include "freq.h"

int main(int argc, char **argv)
{
    const char *mode = argc > 1 ? argv[1] : "";

    if (strcmp(mode, "--top") == 0) {
        char word[64];
        size_t n = most_frequent(stdin, word, sizeof word);
        printf("%s %zu\n", word, n);
        return 0;
    }
    struct counts c = count_stream(stdin);
    if (strcmp(mode, "--words") == 0) {
        printf("%zu\n", c.words);
    } else {
        printf("lines: %zu\n", c.lines);
        printf("words: %zu\n", c.words);
        printf("chars: %zu\n", c.chars);
    }
    return 0;
}
