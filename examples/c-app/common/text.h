#ifndef COMMON_TEXT_H
#define COMMON_TEXT_H

#include <stddef.h>

/* `line` を空白で区切り、各語の先頭を `words` に入れる(`line` は書き換わる)。語の数を返す。 */
size_t split_words(char *line, char **words, size_t max);

/* 英字を小文字にする。 */
void to_lower(char *s);

#endif
