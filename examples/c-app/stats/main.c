/* 標準入力から数を読み、集計を出す。数でないものがあれば終了コード 1。 */
#include <stdio.h>

#include "stats.h"

int main(void)
{
    struct stats s;
    double x;
    int r;

    stats_init(&s);
    while ((r = scanf("%lf", &x)) == 1) {
        stats_add(&s, x);
    }
    if (r != EOF) {
        fprintf(stderr, "stats: not a number in the input\n");
        return 1;
    }
#ifdef DEBUG
    fprintf(stderr, "stats: read %zu numbers\n", s.count);
#endif
    printf("count: %zu\n", s.count);
    printf("sum: %g\n", s.sum);
    printf("mean: %.2f\n", stats_mean(&s));
    printf("min: %g\n", s.min);
    printf("max: %g\n", s.max);
    return 0;
}
