#ifndef STATS_H
#define STATS_H

#include <stddef.h>

/* 数の列の集計。 */
struct stats {
    size_t count;
    double sum;
    double min;
    double max;
};

void stats_init(struct stats *s);
void stats_add(struct stats *s, double x);
double stats_mean(const struct stats *s);

#endif
