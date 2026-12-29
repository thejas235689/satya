#ifndef SATYA_CAMPAIGN_H
#define SATYA_CAMPAIGN_H
#include <stddef.h>
#include <stdint.h>
#include <string.h>

typedef struct { const char *name; int64_t value; } satya_field;
typedef struct { const char *resource; unsigned instance, exclusive; } satya_claim;
typedef struct {
    unsigned index, group, lane, width, delay_us;
    const char *action, *component;
    size_t field_count;
    const satya_field *fields;
    size_t claim_count;
    const satya_claim *claims;
} satya_step;
typedef struct {
    unsigned id;
    uint64_t seed;
    int skew_us;
    size_t count;
    const satya_step *steps;
} satya_case;

static inline int satya_get(const satya_step *s, const char *key, int64_t *value) {
    for (size_t i=0; i<s->field_count; i++) {
        if (!strcmp(s->fields[i].name,key)) {
            *value = s->fields[i].value;
            return 0;
        }
    }
    return -1;
}
#ifdef __cplusplus
extern "C" {
#endif
/* Provide a thread-safe adapter. Return zero after successful completion. */
int satya_execute(const satya_case *test, const satya_step *step);
#ifdef __cplusplus
}
#endif
#endif
