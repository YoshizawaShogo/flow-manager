#ifndef COUNT_H
#define COUNT_H

#include <stddef.h>
#include <stdio.h>

/* 文章の数え上げ。 */
struct counts {
    size_t lines;
    size_t words;
    size_t chars;
};

/* `in` を最後まで読んで数える。 */
struct counts count_stream(FILE *in);

#endif
