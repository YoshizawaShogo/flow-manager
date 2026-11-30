#ifndef WORDS_FREQ_H
#define WORDS_FREQ_H

#include <stddef.h>
#include <stdio.h>

/* `in` の中でいちばん多く出てくる語(小文字にしたもの)を `word` に入れ、その回数を返す。 */
size_t most_frequent(FILE *in, char *word, size_t size);

#endif
