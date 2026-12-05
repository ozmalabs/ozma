# Infrastructure Cleanup Plan

## Overview

This document outlines the plan for removing Python references from the infrastructure as part of the Phase 4 cutover process.

**Status:** Planning  
**Date:** 2026-12-06  
**Priority:** Medium  
**Estimated Effort:** 1-2 weeks

---

## Current State

### Python References Identified

Based on the audit and current codebase, Python references exist in:

1. **Demo Scripts**
   - `demo/run_demo.sh` - References Python controller
   - `demo/record.py` - Python recording script
   - `demo/test_*.py` - Python test scripts

2. **CI/CD Workflows**
   - `.github/workflows/*.yml` - May reference Python tests
   - `.gitlab-ci.yml` - May reference Python tests
   - Other CI configuration files

3. **Docker/Container Files**
   - `Dockerfile` - May install Python dependencies
   - `Containerfile` - May reference Python
   - `docker-compose*.yml` - May include Python services

4. **Development Scripts**
   - `dev/*.sh` - Development helper scripts
   - `scripts/*.sh` - Various utility scripts
   - `scripts/*.py` - Python utility scripts

5. **Installation Scripts**
   - `scripts/install-*.sh` - Installation scripts
   - `scripts/setup-*.sh` - Setup scripts

6. **Documentation**
   - `README.md` - May reference Python
   - `docs/*.md` - May reference Python
   - `CONTRIBUTING.md` - May reference Python

---

## Cleanup Strategy

### Phase 1: Identify All References (Days 1-2)

**Tasks:**
1. Search for all Python references in the codebase
2. Categorize references by type and priority
3. Document each reference with file:line location
4. Assess impact of removing each reference

**Commands:**
```bash
# Find Python references in shell scripts
grep -r "python" --include="*.sh" .

# Find Python references in CI/CD
grep -r "python" --include="*.yml" --include="*.yaml" .

# Find Python references in Docker
grep -r "python" --include="Dockerfile*" --include="Containerfile*" .

# Find Python references in documentation
grep -r "python" --include="*.md" .
```

**Deliverables:**
- Complete inventory of Python references
- Priority classification
- Impact assessment

### Phase 2: Update Demo Scripts (Days 3-4)

**Tasks:**
1. Update `demo/run_demo.sh` to default to Rust
2. Remove or deprecate `demo/record.py`
3. Update or remove Python test scripts
4. Test demo with Rust-only configuration

**Changes:**
- Make Rust the default backend
- Keep Python as optional rollback (`--python` flag)
- Update documentation to reflect Rust-only default

**Testing:**
- Run demo with Rust backend
- Verify all functionality works
- Test rollback path still works

### Phase 3: Update CI/CD Workflows (Days 5-6)

**Tasks:**
1. Update GitHub Actions workflows
2. Update GitLab CI configuration
3. Remove Python test dependencies
4. Add Rust test execution

**Changes:**
- Replace Python test jobs with Rust test jobs
- Remove Python environment setup
- Update artifact paths
- Update deployment scripts

**Testing:**
- Run CI pipeline
- Verify all tests pass
- Check deployment works

### Phase 4: Update Docker/Container Files (Days 7-8)

**Tasks:**
1. Update Dockerfile to remove Python dependencies
2. Update Containerfile if needed
3. Update docker-compose files
4. Test container builds

**Changes:**
- Remove Python installation steps
- Remove Python dependency installation
- Update base image if needed
- Update entrypoint scripts

**Testing:**
- Build containers
- Run containers
- Verify functionality

### Phase 5: Update Development Scripts (Days 9-10)

**Tasks:**
1. Update development helper scripts
2. Update utility scripts
3. Remove or deprecate Python scripts
4. Test development workflows

**Changes:**
- Update scripts to use Rust binaries
- Remove Python dependencies
- Update documentation

**Testing:**
- Run development workflows
- Verify scripts work
- Check documentation accuracy

### Phase 6: Update Installation Scripts (Days 11-12)

**Tasks:**
1. Update installation scripts
2. Remove Python dependency checks
3. Update installation documentation
4. Test installation process

**Changes:**
- Remove Python installation steps
- Update dependency checks
- Update installation documentation

**Testing:**
- Run installation scripts
- Verify installation works
- Test on clean host

### Phase 7: Update Documentation (Days 13-14)

**Tasks:**
1. Update README.md
2. Update documentation files
3. Update CONTRIBUTING.md
4. Review and proofread

**Changes:**
- Remove Python references
- Update to Rust-only instructions
- Update architecture diagrams
- Update examples

**Testing:**
- Review documentation
- Verify accuracy
- Check links and references

---

## Detailed Reference Inventory

### Demo Scripts

| File | Lines | Reference Type | Priority | Action |
|------|-------|----------------|----------|--------|
| `demo/run_demo.sh` | Multiple | Python controller | High | Update to Rust default |
| `demo/record.py` | N/A | Python script | Medium | Deprecate or remove |
| `demo/test_*.py` | Multiple | Python tests | Medium | Update or remove |

### CI/CD Workflows

| File | Lines | Reference Type | Priority | Action |
|------|-------|----------------|----------|--------|
| `.github/workflows/*.yml` | Multiple | Python tests | High | Update to Rust tests |
| `.gitlab-ci.yml` | Multiple | Python tests | High | Update to Rust tests |

### Docker/Container Files

| File | Lines | Reference Type | Priority | Action |
|------|-------|----------------|----------|--------|
| `Dockerfile` | Multiple | Python dependencies | High | Remove Python |
| `Containerfile` | Multiple | Python references | Medium | Update if needed |
| `docker-compose*.yml` | Multiple | Python services | Medium | Update if needed |

### Development Scripts

| File | Lines | Reference Type | Priority | Action |
|------|-------|----------------|----------|--------|
| `dev/*.sh` | Multiple | Python references | Medium | Update scripts |
| `scripts/*.sh` | Multiple | Python references | Medium | Update scripts |
| `scripts/*.py` | N/A | Python scripts | Low | Deprecate or remove |

### Installation Scripts

| File | Lines | Reference Type | Priority | Action |
|------|-------|----------------|----------|--------|
| `scripts/install-*.sh` | Multiple | Python dependencies | High | Remove Python |
| `scripts/setup-*.sh` | Multiple | Python references | Medium | Update scripts |

### Documentation

| File | Lines | Reference Type | Priority | Action |
|------|-------|----------------|----------|--------|
| `README.md` | Multiple | Python references | High | Update to Rust |
| `docs/*.md` | Multiple | Python references | Medium | Update as needed |
| `CONTRIBUTING.md` | Multiple | Python references | Medium | Update to Rust |

---

## Risk Assessment

### High Risk

- **Breaking existing workflows:** Removing Python references may break existing workflows
- **Loss of functionality:** Some functionality may only exist in Python
- **User confusion:** Users may expect Python support

### Medium Risk

- **Incomplete cleanup:** Missing some Python references
- **Documentation drift:** Documentation may become outdated
- **Testing gaps:** May not test all scenarios

### Low Risk

- **Rollback capability:** Python trees are retained for one release
- **Gradual rollout:** Can update incrementally
- **Clear documentation:** Can document changes clearly

---

## Mitigation Strategies

### For High Risks

1. **Breaking existing workflows**
   - Test thoroughly before removing references
   - Maintain rollback capability
   - Document changes clearly

2. **Loss of functionality**
   - Identify Python-only functionality
   - Ensure Rust equivalents exist
   - Document any gaps

3. **User confusion**
   - Clear documentation
   - Migration guide
   - Deprecation notices

### For Medium Risks

1. **Incomplete cleanup**
   - Comprehensive search
   - Peer review
   - Automated checks

2. **Documentation drift**
   - Update documentation with code
   - Regular reviews
   - Automated checks

3. **Testing gaps**
   - Comprehensive testing
   - Test on clean host
   - Test all scenarios

---

## Success Criteria

### Completion Criteria

1. ✅ All Python references removed from infrastructure
2. ✅ All scripts work with Rust-only configuration
3. ✅ CI/CD pipelines pass with Rust tests
4. ✅ Containers build and run correctly
5. ✅ Documentation updated and accurate
6. ✅ Installation scripts work on clean host
7. ✅ Demo works with Rust backend

### Validation Criteria

1. ✅ All tests pass
2. ✅ All scripts work
3. ✅ Documentation is accurate
4. ✅ Clean host installation works
5. ✅ Demo works end-to-end

---

## Timeline

### Week 1

- **Days 1-2:** Identify all references
- **Days 3-4:** Update demo scripts
- **Days 5-6:** Update CI/CD workflows
- **Days 7-8:** Update Docker/Container files

### Week 2

- **Days 9-10:** Update development scripts
- **Days 11-12:** Update installation scripts
- **Days 13-14:** Update documentation

---

## Resource Requirements

### Personnel

- **DevOps Engineer:** 1 (CI/CD, Docker, infrastructure)
- **Developer:** 1 (scripts, documentation)
- **QA Engineer:** 1 (testing, validation)
- **Total:** 3 people

### Time Estimate

- **Total Duration:** 2 weeks
- **Total Effort:** 6 person-weeks
- **Parallel Work:** Can overlap with other work

### Infrastructure

- **Test Environment:** Clean host for testing
- **CI/CD:** Access to update workflows
- **Documentation:** Access to update docs

---

## Next Steps

### Immediate Actions

1. **Complete reference inventory**
   - Search for all Python references
   - Categorize by priority
   - Document findings

2. **Set up test environment**
   - Clean host for testing
   - Access to CI/CD
   - Access to documentation

3. **Begin Phase 1**
   - Start with reference identification
   - Establish patterns
   - Document learnings

### Week 1 Goals

- [ ] Complete reference inventory
- [ ] Update demo scripts
- [ ] Update CI/CD workflows
- [ ] Update Docker/Container files

### Week 2 Goals

- [ ] Update development scripts
- [ ] Update installation scripts
- [ ] Update documentation
- [ ] Final validation and cleanup

---

## Notes

- This plan is a starting point and will be refined as cleanup progresses
- Some Python references may be intentional (e.g., rollback capability)
- Cleanup may reveal opportunities to improve infrastructure
- Python trees will be retained for one-release overlap period
- Final decision on Python removal will be made after validation

---

**Document Status:** ✅ Ready for execution  
**Next Review:** After Week 1 cleanup  
**Owner:** DevOps team  
**Priority:** Medium