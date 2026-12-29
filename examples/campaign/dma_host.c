/* Host reference model. Replace satya_execute with your target API.
 * Two independent banks allow simultaneous transfers without shared writes. */
#include "satya_campaign.h"

typedef struct {
    unsigned source[16], destination[16];
    int64_t beats, offset, write_en;
    int complete;
} bank;
static bank channels[2];

static unsigned pattern(unsigned id, unsigned lane, unsigned i) {
    return (id+1)*1024 + lane*16 + i;
}

int satya_execute(const satya_case *test, const satya_step *s) {
    if (!strcmp(s->action,"reset_dma")) {
        memset(channels,0,sizeof channels);
        for (unsigned lane=0; lane<2; lane++)
            for (unsigned i=0; i<16; i++)
                channels[lane].source[i]=pattern(test->id,lane,i);
        return 0;
    }
    if (!strcmp(s->action,"move_dma")) {
        if (s->lane>=2 || s->claim_count!=1 ||
            strcmp(s->claims[0].resource,"channel_r") ||
            s->claims[0].instance!=s->lane || !s->claims[0].exclusive) return 10;
        bank *b=&channels[s->lane];
        if (satya_get(s,"beats",&b->beats) || satya_get(s,"write_en",&b->write_en) ||
            satya_get(s,"offset_words",&b->offset)) return 11;
        if (b->beats<1 || b->beats>16 || b->offset<0 || b->offset>16-b->beats ||
            (b->write_en!=0 && b->write_en!=1)) return 12;
        unsigned *src=b->write_en ? b->source : b->destination;
        unsigned *dst=b->write_en ? b->destination : b->source;
        memcpy(dst+b->offset,src+b->offset,(size_t)b->beats*sizeof(unsigned));
        b->complete=1;
        return 0;
    }
    if (!strcmp(s->action,"check_dma")) {
        int64_t active;
        if (satya_get(s,"active_channels",&active) || active<1 || active>2) return 16;
        for (unsigned lane=0; lane<active; lane++) {
            const bank *b=&channels[lane];
            if (!b->complete) return 13;
            for (unsigned i=0; i<16; i++) {
                int touched=i>=b->offset && i<b->offset+b->beats;
                unsigned value=pattern(test->id,lane,i);
                if (b->destination[i]!=(touched && b->write_en ? value : 0) ||
                    b->source[i]!=(touched && !b->write_en ? 0 : value)) return 14;
            }
        }
        return 0;
    }
    return 15;
}
