#include "summary.h"

void summary_init(struct summary *s)
{
    s->count = 0;
    s->sum = 0.0;
    s->min = 0.0;
    s->max = 0.0;
}

void summary_add(struct summary *s, double x)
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

double summary_mean(const struct summary *s)
{
    return s->count == 0 ? 0.0 : s->sum / (double)s->count;
}
