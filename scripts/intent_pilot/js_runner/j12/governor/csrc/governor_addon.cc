// Tiny C++20 N-API bridge for the native Rust governor.
// The Rust static library owns the hysteresis state machine and counters.
// This file only marshals numbers and calls the supported V8 isolate policy
// API (`v8::Isolate::SetMemorySaverMode`) on the main isolate.

#include <node_api.h>
#include <v8-isolate.h>

#include <cmath>
#include <cstdint>

#include "governor_ffi.h"

namespace {

struct AddonState {
  OzmaGovernor* governor = nullptr;
  v8::Isolate* isolate = nullptr;
  bool applied_mode = false;
};

bool GetU64(napi_env env, napi_value value, uint64_t* out) {
  double number = 0.0;
  if (napi_get_value_double(env, value, &number) != napi_ok ||
      !std::isfinite(number) || number < 0.0) {
    return false;
  }
  *out = static_cast<uint64_t>(number);
  return true;
}

bool GetBoolValue(napi_env env, napi_value value, bool* out) {
  bool flag = false;
  if (napi_get_value_bool(env, value, &flag) == napi_ok) {
    *out = flag;
    return true;
  }
  uint64_t number = 0;
  if (GetU64(env, value, &number)) {
    *out = number != 0;
    return true;
  }
  return false;
}

bool GetNamed(napi_env env, napi_value object, const char* name,
              napi_value* out) {
  return napi_get_named_property(env, object, name, out) == napi_ok;
}

void ApplyMode(AddonState* state, bool enable) {
  if (state == nullptr || state->governor == nullptr) {
    return;
  }
  bool ok = false;
  if (state->isolate != nullptr) {
    state->isolate->SetMemorySaverMode(enable);
    ok = true;
  }
  ozma_gov_record_apply(state->governor, enable ? 1u : 0u, ok ? 1u : 0u);
  state->applied_mode = ozma_gov_applied_mode(state->governor) != 0;
}

void Cleanup(void* arg) {
  AddonState* state = static_cast<AddonState*>(arg);
  if (state == nullptr || state->governor == nullptr) {
    return;
  }
  const int32_t action = ozma_gov_disable(state->governor, 0, 1);
  if (action == OZMA_GOV_ACTION_DISABLE || state->applied_mode) {
    ApplyMode(state, false);
  }
  ozma_gov_free(state->governor);
  state->governor = nullptr;
  state->applied_mode = false;
}

napi_value InitGovernor(napi_env env, napi_value exports) {
  AddonState* state = new AddonState();

  napi_property_descriptor descriptors[] = {
      {"init", nullptr, [](napi_env e, napi_callback_info info) -> napi_value {
         napi_value result = nullptr;
         size_t argc = 1;
         napi_value argv[1] = {nullptr};
         void* data = nullptr;
         if (napi_get_cb_info(e, info, &argc, argv, nullptr, &data) !=
                 napi_ok ||
             argc < 1 || data == nullptr) {
           napi_throw_error(e, nullptr, "init requires an options object");
           return nullptr;
         }
         AddonState* s = static_cast<AddonState*>(data);
         bool main_thread = false;
         napi_value v = nullptr;
         if (!GetNamed(e, argv[0], "isMainThread", &v) ||
             !GetBoolValue(e, v, &main_thread)) {
           napi_throw_error(e, nullptr, "isMainThread must be numeric or bool");
           return nullptr;
         }
         if (!main_thread) {
           napi_create_int32(e, 0, &result);
           return result;
         }
         if (s->governor != nullptr) {
           napi_create_int32(e, 2, &result);
           return result;
         }
         uint64_t high = 0, low = 0, max_duty = 0, cooldown = 0, interval = 0;
         if (!GetNamed(e, argv[0], "highBytes", &v) ||
             !GetU64(e, v, &high) || !GetNamed(e, argv[0], "lowBytes", &v) ||
             !GetU64(e, v, &low) || !GetNamed(e, argv[0], "maxDutyMs", &v) ||
             !GetU64(e, v, &max_duty) ||
             !GetNamed(e, argv[0], "cooldownMs", &v) ||
             !GetU64(e, v, &cooldown) ||
             !GetNamed(e, argv[0], "intervalMs", &v) ||
             !GetU64(e, v, &interval)) {
           napi_throw_error(e, nullptr, "numeric governor config required");
           return nullptr;
         }
         OzmaGovernorConfig config{high, low, max_duty, cooldown, interval};
         s->governor = ozma_gov_new(&config);
         if (s->governor == nullptr) {
           napi_create_int32(e, -1, &result);
           return result;
         }
         s->isolate = v8::Isolate::GetCurrent();
         if (s->isolate == nullptr) {
           ozma_gov_free(s->governor);
           s->governor = nullptr;
           napi_create_int32(e, -1, &result);
           return result;
         }
         s->applied_mode = false;
         napi_add_env_cleanup_hook(e, Cleanup, s);
         napi_create_int32(e, 1, &result);
         return result;
       },
       nullptr, nullptr, nullptr, napi_default_method, state},
      {"sample", nullptr,
       [](napi_env e, napi_callback_info info) -> napi_value {
         napi_value result = nullptr;
         size_t argc = 5;
         napi_value argv[5] = {nullptr};
         void* data = nullptr;
         if (napi_get_cb_info(e, info, &argc, argv, nullptr, &data) !=
                 napi_ok ||
             argc < 5 || data == nullptr) {
           napi_throw_error(e, nullptr, "sample requires 5 numeric values");
           return nullptr;
         }
         AddonState* s = static_cast<AddonState*>(data);
         uint64_t now = 0, heap_used = 0, heap_total = 0, external = 0,
                  rss = 0;
         if (!GetU64(e, argv[0], &now) || !GetU64(e, argv[1], &heap_used) ||
             !GetU64(e, argv[2], &heap_total) ||
             !GetU64(e, argv[3], &external) || !GetU64(e, argv[4], &rss)) {
           napi_throw_error(e, nullptr, "sample values must be numeric");
           return nullptr;
         }
         if (s->governor != nullptr) {
           const int32_t action =
               ozma_gov_sample(s->governor, now, heap_used, heap_total,
                               external, rss);
           if (action == OZMA_GOV_ACTION_ENABLE ||
               action == OZMA_GOV_ACTION_DISABLE) {
             ApplyMode(s, action == OZMA_GOV_ACTION_ENABLE);
           }
         }
         napi_create_int32(e, s->applied_mode ? 1 : 0, &result);
         return result;
       },
       nullptr, nullptr, nullptr, napi_default_method, state},
      {"disable", nullptr,
       [](napi_env e, napi_callback_info info) -> napi_value {
         napi_value result = nullptr;
         size_t argc = 2;
         napi_value argv[2] = {nullptr};
         void* data = nullptr;
         uint64_t now = 0;
         uint64_t exiting = 0;
         if (napi_get_cb_info(e, info, &argc, argv, nullptr, &data) !=
                 napi_ok ||
             argc < 1 || data == nullptr) {
           napi_throw_error(e, nullptr, "disable requires a timestamp");
           return nullptr;
         }
         AddonState* s = static_cast<AddonState*>(data);
         if (!GetU64(e, argv[0], &now) ||
             (argc >= 2 && !GetU64(e, argv[1], &exiting))) {
           napi_throw_error(e, nullptr, "disable values must be numeric");
           return nullptr;
         }
         int32_t action = OZMA_GOV_ACTION_NONE;
         if (s->governor != nullptr) {
           action = ozma_gov_disable(s->governor, now, exiting != 0 ? 1u : 0u);
           if (action == OZMA_GOV_ACTION_DISABLE || s->applied_mode) {
             ApplyMode(s, false);
           }
         }
         napi_create_int32(e, action == OZMA_GOV_ACTION_DISABLE ? 1 : 0,
                           &result);
         return result;
       },
       nullptr, nullptr, nullptr, napi_default_method, state},
      {"stats", nullptr,
       [](napi_env e, napi_callback_info info) -> napi_value {
         napi_value result = nullptr;
         napi_value this_arg = nullptr;
         napi_value argv[1] = {nullptr};
         void* data = nullptr;
         size_t argc = 0;
         if (napi_get_cb_info(e, info, &argc, argv, &this_arg, &data) !=
                 napi_ok ||
             data == nullptr) {
           napi_throw_error(e, nullptr, "stats unavailable");
           return nullptr;
         }
         AddonState* s = static_cast<AddonState*>(data);
         if (napi_create_object(e, &result) != napi_ok) {
           return nullptr;
         }
         OzmaGovernorStats stats{};
         if (s->governor != nullptr) {
           ozma_gov_stats(s->governor, &stats);
         }
         const struct {
           const char* name;
           uint64_t value;
         } fields[] = {
             {"samples", stats.samples},
             {"high_triggers", stats.high_triggers},
             {"low_restores", stats.low_restores},
             {"duty_restores", stats.duty_restores},
             {"cooldown_blocks", stats.cooldown_blocks},
             {"cooldown_expirations", stats.cooldown_expirations},
             {"manual_restores", stats.manual_restores},
             {"exit_restores", stats.exit_restores},
             {"apply_on_ok", stats.apply_on_ok},
             {"apply_off_ok", stats.apply_off_ok},
             {"apply_failures", stats.apply_failures},
             {"active_ms_total", stats.active_ms_total},
             {"max_active_ms", stats.max_active_ms},
             {"cooldown_ms_total", stats.cooldown_ms_total},
             {"peak_pressure_bytes", stats.peak_pressure_bytes},
             {"peak_heap_used_bytes", stats.peak_heap_used_bytes},
             {"peak_heap_total_bytes", stats.peak_heap_total_bytes},
             {"peak_external_bytes", stats.peak_external_bytes},
             {"peak_anon_bytes", stats.peak_anon_bytes},
             {"last_pressure_bytes", stats.last_pressure_bytes},
             {"last_heap_used_bytes", stats.last_heap_used_bytes},
             {"last_heap_total_bytes", stats.last_heap_total_bytes},
             {"last_external_bytes", stats.last_external_bytes},
             {"last_anon_bytes", stats.last_anon_bytes},
             {"state", stats.state},
             {"mode", stats.mode},
             {"enabled", stats.enabled},
             {"high_bytes", stats.high_bytes},
             {"low_bytes", stats.low_bytes},
             {"max_duty_ms", stats.max_duty_ms},
             {"cooldown_ms", stats.cooldown_ms},
             {"interval_ms", stats.interval_ms},
         };
         for (const auto& field : fields) {
           napi_value number = nullptr;
           napi_create_double(e, static_cast<double>(field.value), &number);
           napi_set_named_property(e, result, field.name, number);
         }
         return result;
       },
       nullptr, nullptr, nullptr, napi_default_method, state},
  };
  napi_define_properties(env, exports,
                         sizeof(descriptors) / sizeof(descriptors[0]),
                         descriptors);
  return exports;
}

}  // namespace

NAPI_MODULE_INIT() { return InitGovernor(env, exports); }
