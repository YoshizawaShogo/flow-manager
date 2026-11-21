#include "numbers.h"

#include <stdlib.h>

int parse_number(const char *s, double *out)
{
    char *end;
    double x = strtod(s, &end);

    if (end == s || *end != '\0') {
        return 0;
    }
    *out = x;
    return 1;
}
