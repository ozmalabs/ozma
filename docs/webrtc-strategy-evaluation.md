# WebRTC Strategy Evaluation

## Overview

This document evaluates the WebRTC implementation strategy for the Ozma Rust migration, comparing the Python helper approach with native Rust WebRTC implementation.

**Status:** Evaluation  
**Date:** 2026-12-06  
**Priority:** Medium  
**Estimated Effort:** 1 week (evaluation) + 2-4 weeks (implementation if chosen)

---

## Current State

### Existing Implementation

The current WebRTC implementation uses a **Python helper approach**:

- **Helper:** `scripts/webrtc/gst_webrtc_worker.py` (GStreamer/Python)
- **Node Integration:** `ozma-node` supervises the helper process
- **Communication:** Unix socket with JSON signaling
- **Media:** GStreamer pipeline for video/audio encoding

### Current Capabilities

**Video:**
- ✅ H.264 encoding
- ✅ Multiple resolutions
- ✅ Configurable frame rates
- ✅ Bitrate control

**Audio:**
- ✅ Opus encoding
- ✅ Multiple audio sources
- ✅ Configurable sample rates

**Features:**
- ✅ ICE/DTLS negotiation
- ✅ SDP offer/answer
- ✅ Bitrate adaptation
- ✅ Multi-console support (per-console helpers)

### Current Limitations

**Performance:**
- ❌ Python helper adds overhead
- ❌ Process communication overhead
- ❌ Limited to single helper per console

**Features:**
- ❌ No native Rust WebRTC
- ❌ Limited ICE server support
- ❌ No TURN relay support (in node)
- ❌ No RTCP/rate measurement

**Maintenance:**
- ❌ Python dependency
- ❌ Separate codebase to maintain
- ❌ GStreamer dependency

---

## Strategy Options

### Option 1: Keep Python Helper (Recommended for Cutover)

**Description:** Maintain the existing Python helper approach for the cutover release.

**Pros:**
- ✅ Already working and tested
- ✅ No additional development effort
- ✅ Proven stability
- ✅ Can be replaced later
- ✅ Maintains current functionality

**Cons:**
- ❌ Maintains Python dependency
- ❌ Performance overhead
- ❌ Separate codebase to maintain
- ❌ Not "pure Rust"

**Implementation Effort:** 0 weeks (already implemented)

**Risk:** Low

**Recommendation:** ✅ **RECOMMENDED FOR CUTOVER**

### Option 2: Implement Native Rust WebRTC (Recommended for Post-Cutover)

**Description:** Implement native Rust WebRTC using `webrtc-rs` or similar library.

**Pros:**
- ✅ Removes Python dependency
- ✅ Better performance
- ✅ Single codebase
- ✅ More control and flexibility
- ✅ "Pure Rust" implementation
- ✅ Better integration with Ozma

**Cons:**
- ❌ Requires development effort
- ❌ May introduce new bugs
- ❌ Requires testing and validation
- ❌ May not have all features initially

**Implementation Effort:** 2-4 weeks

**Risk:** Medium

**Recommendation:** ✅ **RECOMMENDED FOR POST-CUTOVER**

### Option 3: Hybrid Approach

**Description:** Implement native Rust WebRTC for some features, keep Python helper for others.

**Pros:**
- ✅ Gradual migration
- ✅ Can keep proven features
- ✅ Can add new features in Rust

**Cons:**
- ❌ More complex architecture
- ❌ Two codebases to maintain
- ❌ May not simplify things

**Implementation Effort:** 3-5 weeks

**Risk:** Medium-High

**Recommendation:** ⚠️ **NOT RECOMMENDED** (too complex)

---

## Native Rust WebRTC Evaluation

### Available Libraries

#### 1. webrtc-rs

**Description:** Rust implementation of WebRTC based on Google's WebRTC.

**Pros:**
- ✅ Comprehensive WebRTC implementation
- ✅ Active development
- ✅ Good documentation
- ✅ Used in production

**Cons:**
- ❌ Large dependency
- ❌ May be overkill for Ozma's needs
- ❌ Complex API

**Suitability:** ⚠️ May be too heavy for Ozma

#### 2. str0m

**Description:** Rust WebRTC implementation focused on simplicity.

**Pros:**
- ✅ Simpler API
- ✅ Focused on core WebRTC
- ✅ Easier to integrate
- ✅ Active development

**Cons:**
- ❌ Less comprehensive than webrtc-rs
- ❌ May lack some features
- ❌ Smaller community

**Suitability:** ✅ **RECOMMENDED** for Ozma

#### 3. Custom Implementation

**Description:** Build custom WebRTC implementation using Rust crates.

**Pros:**
- ✅ Full control
- ✅ Optimized for Ozma's needs
- ✅ Can be lightweight

**Cons:**
- ❌ Very high development effort
- ❌ High risk
- ❌ May not be production-ready
- ❌ Maintenance burden

**Suitability:** ❌ **NOT RECOMMENDED** (too risky)

### Implementation Plan (If Chosen)

#### Phase 1: Research and Design (Week 1)

**Tasks:**
- [ ] Research `str0m` library
- [ ] Evaluate feasibility
- [ ] Design integration architecture
- [ ] Create implementation plan
- [ ] Estimate effort

**Deliverables:**
- Research report
- Design document
- Implementation plan

#### Phase 2: Core Implementation (Week 2-3)

**Tasks:**
- [ ] Implement WebRTC core
- [ ] Implement video encoding
- [ ] Implement audio encoding
- [ ] Implement ICE/DTLS
- [ ] Implement SDP negotiation

**Deliverables:**
- Core WebRTC implementation
- Video/audio encoding
- ICE/DTLS support
- SDP negotiation

#### Phase 3: Integration (Week 3-4)

**Tasks:**
- [ ] Integrate with ozma-node
- [ ] Integrate with capture pipeline
- [ ] Integrate with audio pipeline
- [ ] Update API routes
- [ ] Update configuration

**Deliverables:**
- Integrated WebRTC implementation
- Updated API routes
- Updated configuration

#### Phase 4: Testing and Validation (Week 4)

**Tasks:**
- [ ] Write unit tests
- [ ] Write integration tests
- [ ] Test with real peers
- [ ] Test with browsers
- [ ] Performance testing

**Deliverables:**
- Comprehensive test suite
- Validation report
- Performance benchmarks

---

## Decision Matrix

| Criteria | Python Helper | Native Rust (str0m) | Native Rust (webrtc-rs) | Custom |
|----------|---------------|---------------------|-------------------------|---------|
| **Development Effort** | 0 weeks | 2-4 weeks | 4-6 weeks | 8-12 weeks |
| **Risk** | Low | Medium | Medium-High | High |
| **Performance** | Medium | High | High | Very High |
| **Python Dependency** | Yes | No | No | No |
| **Maintenance** | Medium | Low | Low | High |
| **Features** | Complete | Good | Complete | Custom |
| **Integration** | Good | Good | Good | Best |
| **Recommendation** | ✅ Cutover | ✅ Post-Cutover | ⚠️ Maybe | ❌ No |

---

## Recommendation

### For Cutover Release

**✅ Use Python Helper (Option 1)**

**Rationale:**
- Already working and tested
- No additional development effort
- Maintains current functionality
- Can be replaced later
- Reduces risk for cutover

**Implementation:**
- No changes needed
- Keep current Python helper
- Document as temporary solution
- Plan for future replacement

### For Post-Cutover Release

**✅ Implement Native Rust WebRTC with str0m (Option 2)**

**Rationale:**
- Removes Python dependency
- Better performance
- Single codebase
- More control and flexibility
- "Pure Rust" implementation
- str0m is suitable for Ozma's needs

**Implementation:**
- Follow implementation plan above
- 2-4 weeks effort
- Medium risk
- High reward

---

## Next Steps

### Immediate Actions

1. **For Cutover:**
   - [ ] Document Python helper as temporary solution
   - [ ] Plan for future replacement
   - [ ] No immediate action required

2. **For Post-Cutover:**
   - [ ] Research `str0m` library
   - [ ] Evaluate feasibility
   - [ ] Create detailed implementation plan
   - [ ] Estimate effort
   - [ ] Schedule implementation

### Decision Points

1. **When to decide on native Rust WebRTC?**
   - After cutover is complete
   - After Python test migration is complete
   - After infrastructure cleanup is complete

2. **Who should make the decision?**
   - Architecture team
   - Project lead
   - Development team

3. **What criteria should be used?**
   - Performance requirements
   - Maintenance burden
   - Development effort
   - Risk assessment

---

## Risk Assessment

### For Python Helper (Cutover)

**Risk:** Low

**Mitigation:**
- Already tested and working
- Document as temporary solution
- Plan for future replacement

### For Native Rust WebRTC (Post-Cutover)

**Risk:** Medium

**Mitigation:**
- Thorough research and design
- Comprehensive testing
- Gradual rollout
- Rollback plan

---

## Conclusion

**Recommendation:** 
- **Cutover:** Use Python helper (Option 1)
- **Post-Cutover:** Implement native Rust WebRTC with str0m (Option 2)

This approach:
- Reduces risk for cutover
- Maintains current functionality
- Plans for future improvement
- Removes Python dependency eventually
- Improves performance and maintainability

---

**Document Status:** ✅ Complete  
**Next Review:** After cutover  
**Owner:** Architecture team  
**Priority:** Medium