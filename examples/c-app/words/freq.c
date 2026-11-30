#include "freq.h"

#include <string.h>

#include "text.h"

#define MAX_WORDS 1024
#define WORD_LEN 64

struct entry {
    char word[WORD_LEN];
    size_t count;
};

static struct entry table[MAX_WORDS];

size_t most_frequent(FILE *in, char *word, size_t size)
{
    size_t used = 0;
    size_t best = 0;
    char line[4096];
    char *words[256];

    word[0] = '\0';
    while (fgets(line, sizeof line, in) != NULL) {
        size_t n = split_words(line, words, 256);
        for (size_t i = 0; i < n; i++) {
            size_t j;
            to_lower(words[i]);
            for (j = 0; j < used; j++) {
                if (strncmp(table[j].word, words[i], WORD_LEN - 1) == 0) {
                    break;
                }
            }
            if (j == used) {
                if (used == MAX_WORDS) {
                    continue;
                }
                strncpy(table[j].word, words[i], WORD_LEN - 1);
                used++;
            }
            table[j].count++;
            if (table[j].count > best) {
                best = table[j].count;
                strncpy(word, table[j].word, size - 1);
                word[size - 1] = '\0';
            }
        }
    }
    return best;
}
