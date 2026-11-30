#ifndef STATS_SUMMARY_H
#define STATS_SUMMARY_H

#include <stddef.h>

/* 数の列の集計。 */
struct summary {
    size_t count;
    double sum;
    double min;
    double max;
};

void summary_init(struct summary *s);
void summary_add(struct summary *s, double x);
double summary_mean(const struct summary *s);

#endif
