#ifndef SCO_FFI_H
#define SCO_FFI_H

#include <stdint.h>
#include <stdbool.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct ScoSession ScoSession;
typedef void (*ScoEventCallback)(void *ctx, const char *json_event);

ScoSession *sco_engine_create(const char *json_cfg);
void sco_engine_on_event(ScoSession *h, ScoEventCallback cb, void *ctx);
void sco_engine_mark_recording(ScoSession *h);
void sco_engine_tick_countdown(ScoSession *h);
int32_t sco_engine_countdown_remaining(ScoSession *h);
uint8_t sco_engine_state(ScoSession *h);
bool sco_engine_pause(ScoSession *h);
bool sco_engine_resume(ScoSession *h);
void sco_engine_stop(ScoSession *h);
void sco_engine_mark_done(ScoSession *h, const char *final_path);
void sco_engine_mark_failed(ScoSession *h, const char *msg);
void sco_engine_set_preparing(ScoSession *h, const char *status);
void sco_engine_stat_add(ScoSession *h, const char *key, uint64_t n);
uint64_t sco_engine_recording_ms(ScoSession *h);
char *sco_engine_report_json(ScoSession *h);
char *sco_engine_part_path(ScoSession *h);
char *sco_profiles_json(void);
char *sco_auto_profile_json(uint8_t tier);
char *sco_last_error(void);
void sco_str_free(char *s);
void sco_engine_free(ScoSession *h);

#ifdef __cplusplus
}
#endif
#endif
