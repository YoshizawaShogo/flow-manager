/* 標準入力から数を読み、集計を出す。数でないものがあれば終了コード 1。 */
#include <stdio.h>

#include "numbers.h"
#include "summary.h"
#include "text.h"

int main(void)
{
    struct summary s;
    char line[4096];
    char *words[256];

    summary_init(&s);
    while (fgets(line, sizeof line, stdin) != NULL) {
        size_t n = split_words(line, words, 256);
        for (size_t i = 0; i < n; i++) {
            double x;
            if (!parse_number(words[i], &x)) {
                fprintf(stderr, "stats: not a number: %s\n", words[i]);
                return 1;
            }
            summary_add(&s, x);
        }
    }
#ifdef DEBUG
    fprintf(stderr, "stats: read %zu numbers\n", s.count);
#endif
    printf("count: %zu\n", s.count);
    printf("sum: %g\n", s.sum);
    printf("mean: %.2f\n", summary_mean(&s));
    printf("min: %g\n", s.min);
    printf("max: %g\n", s.max);
    return 0;
}
