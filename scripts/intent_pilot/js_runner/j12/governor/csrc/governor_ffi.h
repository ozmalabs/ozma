#ifndef OZMA_GOVERNOR_FFI_H_
#define OZMA_GOVERNOR_FFI_H_

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define OZMA_GOV_ACTION_NONE 0
#define OZMA_GOV_ACTION_ENABLE 1
#define OZMA_GOV_ACTION_DISABLE 2

typedef struct OzmaGovernorConfig {
  uint64_t high_bytes;
  uint64_t low_bytes;
  uint64_t max_duty_ms;
  uint64_t cooldown_ms;
  uint64_t interval_ms;
} OzmaGovernorConfig;

typedef struct OzmaGovernorStats {
  uint64_t samples;
  uint64_t high_triggers;
  uint64_t low_restores;
  uint64_t duty_restores;
  uint64_t cooldown_blocks;
  uint64_t cooldown_expirations;
  uint64_t manual_restores;
  uint64_t exit_restores;
  uint64_t apply_on_ok;
  uint64_t apply_off_ok;
  uint64_t apply_failures;
  uint64_t active_ms_total;
  uint64_t max_active_ms;
  uint64_t cooldown_ms_total;
  uint64_t peak_pressure_bytes;
  uint64_t peak_heap_used_bytes;
  uint64_t peak_heap_total_bytes;
  uint64_t peak_external_bytes;
  uint64_t peak_anon_bytes;
  uint64_t last_pressure_bytes;
  uint64_t last_heap_used_bytes;
  uint64_t last_heap_total_bytes;
  uint64_t last_external_bytes;
  uint64_t last_anon_bytes;
  uint64_t state;
  uint64_t mode;
  uint64_t enabled;
  uint64_t high_bytes;
  uint64_t low_bytes;
  uint64_t max_duty_ms;
  uint64_t cooldown_ms;
  uint64_t interval_ms;
} OzmaGovernorStats;

typedef struct OzmaGovernor OzmaGovernor;

OzmaGovernor* ozma_gov_new(const OzmaGovernorConfig* config);
void ozma_gov_free(OzmaGovernor* governor);
int32_t ozma_gov_sample(OzmaGovernor* governor, uint64_t now_ms,
                        uint64_t heap_used, uint64_t heap_total,
                        uint64_t external, uint64_t rss_bytes);
void ozma_gov_record_apply(OzmaGovernor* governor, uint32_t enabled_mode,
                           uint32_t ok);
int32_t ozma_gov_disable(OzmaGovernor* governor, uint64_t now_ms,
                         uint32_t exiting);
int32_t ozma_gov_stats(const OzmaGovernor* governor, OzmaGovernorStats* out);
int32_t ozma_gov_applied_mode(const OzmaGovernor* governor);

#ifdef __cplusplus
}
#endif

#endif  // OZMA_GOVERNOR_FFI_H_
