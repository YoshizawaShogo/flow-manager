#include "stats.h"

void stats_init(struct stats *s)
{
    s->count = 0;
    s->sum = 0.0;
    s->min = 0.0;
    s->max = 0.0;
}

void stats_add(struct stats *s, double x)
{
    if (s->count == 0 || x < s->min) {
        s->min = x;
    }
    if (s->count == 0 || x > s->max) {
        s->max = x;
    }
    s->count++;
    s->sum += x;
}

double stats_mean(const struct stats *s)
{
    return s->count == 0 ? 0.0 : s->sum / (double)s->count;
}
