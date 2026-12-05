# Python Test Migration Plan

## Overview

This document outlines the plan for migrating Python controller tests to Rust equivalents as part of the Phase 4 cutover process.

**Status:** Planning  
**Date:** 2026-12-06  
**Total Python Test Files:** 186  
**Controller Test Files:** 122  
**Total Test Lines:** 77,331

---

## Current State

### Python Test Distribution

- **Total test files:** 186
- **Controller unit tests:** 122
- **Total lines of test code:** 77,331
- **Current pass rate:** 98.2% (3,573 passing tests)

### Test Categories Identified

Based on file names, tests can be categorized:

1. **Core Controller Tests** (High Priority)
   - API governance, authentication, alerts
   - Node management, registration, heartbeats
   - Session management, routing

2. **Media & Streaming** (Medium Priority)
   - Audio fabric, capture, streaming
   - Camera, recording, moonlight integration
   - WebRTC, HLS

3. **Hardware & Devices** (Medium Priority)
   - Device IR, sensors, USB
   - Bluetooth, display, input

4. **Infrastructure** (Low Priority)
   - Backup, cloud, compliance
   - Auto-configure, asset management

5. **UI & User Features** (Low Priority)
   - Clipboard, desktop features
   - UI hints, scene management

---

## Migration Strategy

### Phase 1: High Priority Tests (Weeks 1-2)

**Focus:** Core controller functionality that directly impacts cutover

**Target Tests:**
- `test_api_governance.py` - API scope enforcement
- `test_auth.py` - Authentication and authorization
- `test_alerts.py` - Alert system
- `test_node_*` - Node management tests
- `test_registration.py` - Node registration
- `test_heartbeat.py` - Heartbeat mechanism

**Estimated Effort:** 2 weeks  
**Estimated Files:** 15-20 files  
**Estimated Lines:** 10,000-15,000 lines

### Phase 2: Media & Streaming Tests (Weeks 3-4)

**Focus:** Media pipeline and streaming functionality

**Target Tests:**
- `test_audio_fabric.py` - Audio routing
- `test_capture_*` - Capture providers
- `test_streaming.py` - HLS/WebRTC streaming
- `test_camera_*` - Camera functionality
- `test_moonlight.py` - Moonlight integration

**Estimated Effort:** 2 weeks  
**Estimated Files:** 20-25 files  
**Estimated Lines:** 12,000-15,000 lines

### Phase 3: Hardware & Device Tests (Weeks 5-6)

**Focus:** Hardware integration and device management

**Target Tests:**
- `test_device_ir_*` - Device IR artifacts
- `test_sensors.py` - Sensor collection
- `test_usb.py` - USB functionality
- `test_bluetooth.py` - Bluetooth management
- `test_display.py` - Display management

**Estimated Effort:** 2 weeks  
**Estimated Files:** 15-20 files  
**Estimated Lines:** 8,000-12,000 lines

### Phase 4: Infrastructure Tests (Weeks 7-8)

**Focus:** Backup, cloud, and infrastructure features

**Target Tests:**
- `test_backup_*.py` - Backup functionality
- `test_cloud_*.py` - Cloud integration
- `test_compliance_reports.py` - Compliance
- `test_auto_configure.py` - Auto-configuration
- `test_asset_*.py` - Asset management

**Estimated Effort:** 2 weeks  
**Estimated Files:** 15-20 files  
**Estimated Lines:** 8,000-12,000 lines

### Phase 5: UI & User Feature Tests (Weeks 9-10)

**Focus:** User-facing features and UI integration

**Target Tests:**
- `test_clipboard_*.py` - Clipboard functionality
- `test_ui_*.py` - UI hints and scenes
- `test_desktop_*.py` - Desktop features
- `test_session_*.py` - Session management

**Estimated Effort:** 2 weeks  
**Estimated Files:** 10-15 files  
**Estimated Lines:** 5,000-8,000 lines

---

## Migration Approach

### For Each Test File

1. **Analyze Python Test**
   - Understand test purpose and coverage
   - Identify dependencies and mocks
   - Document test scenarios

2. **Design Rust Equivalent**
   - Map Python test structure to Rust test modules
   - Identify required fixtures and test data
   - Plan integration with Rust test framework

3. **Implement Rust Test**
   - Write Rust test code
   - Create necessary fixtures
   - Implement mock/stub infrastructure

4. **Validate Equivalence**
   - Run both Python and Rust tests
   - Verify same scenarios are covered
   - Compare test results and coverage

5. **Document Migration**
   - Update test documentation
   - Note any differences or improvements
   - Record migration decisions

### Test Framework Mapping

| Python Framework | Rust Equivalent |
|-----------------|----------------|
| pytest | cargo test |
| pytest fixtures | #[test] functions with setup |
| pytest-mock | mockall crate |
| pytest-asyncio | tokio::test |
| assertions | assert_eq!, assert! |
| parametrize | #[test_case] or loop |

---

## Resource Requirements

### Personnel

- **Senior Developer:** 1 (architecture, complex tests)
- **Developer:** 2 (test implementation)
- **QA Engineer:** 1 (validation, equivalence testing)
- **Total:** 4 people

### Time Estimate

- **Total Duration:** 10 weeks (2.5 months)
- **Total Effort:** 40 person-weeks
- **Parallel Work:** Phases can overlap with other work

### Infrastructure

- **Test Environment:** Rust development environment
- **CI/CD:** Update CI to run Rust tests
- **Documentation:** Update test documentation

---

## Success Criteria

### Phase Completion Criteria

For each phase to be considered complete:

1. ✅ All target test files migrated to Rust
2. ✅ Rust tests pass with equivalent coverage
3. ✅ Python tests can be deprecated (but not deleted yet)
4. ✅ Documentation updated
5. ✅ CI/CD pipeline updated

### Overall Migration Criteria

1. ✅ All 186 Python test files migrated
2. ✅ Rust test suite covers all Python test scenarios
3. ✅ Test pass rate ≥ 98% (matching Python baseline)
4. ✅ Test execution time ≤ Python baseline
5. ✅ Python test trees can be removed (after one-release overlap)

---

## Risk Assessment

### High Risk

- **Complex test scenarios:** Some Python tests may have complex mocking that's difficult to replicate
- **Integration dependencies:** Tests may depend on external services or hardware
- **Test equivalence:** Ensuring Rust tests cover same scenarios as Python tests

### Medium Risk

- **Resource allocation:** Finding 4 developers for 10 weeks
- **Timeline pressure:** Migration must complete before Python retirement
- **Regression risk:** Migration may introduce new bugs

### Low Risk

- **Test framework differences:** Rust test framework is well-established
- **Documentation:** Existing documentation provides good foundation
- **CI/CD updates:** Straightforward to update CI pipeline

---

## Mitigation Strategies

### For High Risks

1. **Complex test scenarios**
   - Start with simplest tests to build confidence
   - Create mock infrastructure early
   - Use test-driven development approach

2. **Integration dependencies**
   - Identify external dependencies early
   - Create integration test environment
   - Document dependencies and workarounds

3. **Test equivalence**
   - Run both Python and Rust tests in parallel
   - Compare coverage and results
   - Document any differences or improvements

### For Medium Risks

1. **Resource allocation**
   - Prioritize migration work
   - Train additional developers if needed
   - Consider outsourcing some work

2. **Timeline pressure**
   - Track progress weekly
   - Adjust timeline if needed
   - Focus on high-priority tests first

3. **Regression risk**
   - Comprehensive testing
   - Gradual rollout
   - Maintain Python tests as fallback

---

## Next Steps

### Immediate Actions

1. **Prioritize test files**
   - Review all 186 test files
   - Categorize by priority
   - Identify dependencies

2. **Set up infrastructure**
   - Create Rust test environment
   - Set up mock infrastructure
   - Update CI/CD pipeline

3. **Begin Phase 1**
   - Start with high-priority tests
   - Establish patterns and practices
   - Document learnings

### Week 1 Goals

- [ ] Complete test file analysis
- [ ] Prioritize all 186 test files
- [ ] Set up Rust test environment
- [ ] Begin migration of first 3-5 high-priority tests
- [ ] Establish migration patterns and practices

### Month 1 Goals

- [ ] Complete Phase 1 (high-priority tests)
- [ ] Complete Phase 2 (media & streaming tests)
- [ ] Establish migration patterns
- [ ] Update documentation

### Month 2 Goals

- [ ] Complete Phase 3 (hardware & device tests)
- [ ] Complete Phase 4 (infrastructure tests)
- [ ] Complete Phase 5 (UI & user feature tests)
- [ ] Final validation and cleanup

---

## Notes

- This plan is a starting point and will be refined as migration progresses
- Some tests may not need migration (e.g., Python-specific tests)
- Migration may reveal opportunities to improve test coverage
- Python tests will be retained for one-release overlap period
- Final decision on Python test removal will be made after validation

---

**Document Status:** ✅ Ready for execution  
**Next Review:** After Week 1 analysis  
**Owner:** Development team  
**Priority:** High