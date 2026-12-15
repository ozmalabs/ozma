# INT-1 C0 replay report

## Scenarios (all judged)

| scenario | steps | differences | explained by | expect not met |
|---|---|---|---|---|
| 01-register-profiles | 18 | 1 | C2/C3 D7 | - |
| 02-reregister | 16 | 0 | - | - |
| 03-heartbeat | 9 | 1 | C2/C3 D7 | - |
| 04-focus | 11 | 0 | - | - |
| 05-scenario-focus | 17 | 4 | C2/C3 D5 | [11, 12, 16] |
| 06-node-token-auth | 30 | 8 | C2/C3 D1, C2/C3 D2 | - |
| 07-node-token-open | 13 | 0 | - | - |
| 08-token-fallback | 8 | 0 | - | - |
| 09-users-scopes | 45 | 7 | C1 D3, C1 D3 (consequence), C1 D6, C1 D6 (consequence) | [35, 37, 40, 41] |
| 10-auth-disabled | 14 | 0 | - | - |
| 11-restart-recovery | 31 | 18 | C2/C3 D2, C2/C3 D4, C2/C3 D8 | [13, 14, 15, 16, 17, 24, 26] |
| 12-node-removal | 18 | 1 | C2/C3 D8 | [7] |
| 13-node-removal-auth | 12 | 3 | C2/C3 D2 | - |
| 14-status-events | 22 | 0 | - | - |
| 15-node-fields | 28 | 0 | - | - |
| 16-node-sessions-errors | 15 | 0 | - | - |

## Differences through the integrated binary

| scenario | step | kind | detail | severity | explained by |
|---|---|---|---|---|---|
| 01-register-profiles | 10 register with malformed display_outputs JSON | status | 500 != 400 | known-defect | C2/C3 D7 |
| 03-heartbeat | 9 heartbeat with non-string node_id | status | 500 != 422 | known-defect | C2/C3 D7 |
| 05-scenario-focus | 11 activate ghost (bound node offline) | status | 200 != 409 | known-defect | C2/C3 D5 |
| 05-scenario-focus | 12 status after ghost | body | response bodies differ | known-defect | C2/C3 D5 |
| 05-scenario-focus | 16 status: scenario id is stale after direct activation | body | response bodies differ | error | C2/C3 D5 |
| 05-scenario-focus | 17 list scenarios | body | response bodies differ | error | C2/C3 D5 |
| 06-node-token-auth | 15 unauthenticated re-registration after revoke | body | response bodies differ | known-defect | C2/C3 D1 |
| 06-node-token-auth | 15 unauthenticated re-registration after revoke | state | state files differ | known-defect | C2/C3 D1 |
| 06-node-token-auth | 16 metadata after re-registration | body | response bodies differ | known-defect | C2/C3 D1 |
| 06-node-token-auth | 17 re-minted token is accepted | status | 503 != 401 | known-defect | C2/C3 D1 |
| 06-node-token-auth | 20 new node registers with a caller-chosen api_token | body | response bodies differ | known-defect | C2/C3 D2 |
| 06-node-token-auth | 20 new node registers with a caller-chosen api_token | state | state files differ | known-defect | C2/C3 D2 |
| 06-node-token-auth | 21 self-chosen token authenticates | status | 503 != 401 | known-defect | C2/C3 D2 |
| 06-node-token-auth | 28 revocation feed with current node token | status | 404 != 401 | error | C2/C3 D1 |
| 09-users-scopes | 35 member updates own profile | status | 403 != 200 | known-defect | C1 D6 |
| 09-users-scopes | 36 owner changes member role | body | response bodies differ | error | C1 D6 (consequence) |
| 09-users-scopes | 36 owner changes member role | state | state files differ | error | C1 D6 (consequence) |
| 09-users-scopes | 37 member JWT keeps write after role change | status | 200 != 403 | known-defect | C1 D3 |
| 09-users-scopes | 39 delete guest | state | state files differ | error | C1 D6 (consequence) |
| 09-users-scopes | 40 deleted user's JWT still reads nodes | status | 200 != 401 | known-defect | C1 D3 |
| 09-users-scopes | 41 deleted user's me | status | 404 != 401 | error | C1 D3 (consequence) |
| 11-restart-recovery | 2 register hardware with api_token | body | response bodies differ | error | C2/C3 D2 |
| 11-restart-recovery | 2 register hardware with api_token | state | state files differ | error | C2/C3 D2 |
| 11-restart-recovery | 3 register vm without api_token | state | state files differ | error | C2/C3 D2 |
| 11-restart-recovery | 4 register desktop | state | state files differ | error | C2/C3 D2 |
| 11-restart-recovery | 5 rotate vm token | state | state files differ | error | C2/C3 D2 |
| 11-restart-recovery | 7 create scenario work | state | state files differ | error | C2/C3 D2 |
| 11-restart-recovery | 9 create member | state | state files differ | error | C2/C3 D2 |
| 11-restart-recovery | 10 member login | state | state files differ | error | C2/C3 D2 |
| 11-restart-recovery | 13 JWT from before the restart is still valid; registry is empty | body | response bodies differ | known-defect | C2/C3 D4 |
| 11-restart-recovery | 14 status after restart | body | response bodies differ | known-defect | C2/C3 D4 |
| 11-restart-recovery | 15 heartbeat from a node registered before the restart | status | 404 != 200 | known-defect | C2/C3 D4 |
| 11-restart-recovery | 16 token metadata for a stored token while the node is absent | status | 404 != 200 | error | C2/C3 D8 |
| 11-restart-recovery | 17 revoke a stored token while the node is absent | status | 404 != 200 | known-defect | C2/C3 D8 |
| 11-restart-recovery | 18 rotated vm token survives the restart | status | 503 != 401 | error | C2/C3 D8 |
| 11-restart-recovery | 24 token metadata after recovery | body | response bodies differ | error | C2/C3 D8 |
| 11-restart-recovery | 26 scenarios persisted, activation lost | body | response bodies differ | error | C2/C3 D4 |
| 11-restart-recovery | 30 registry is empty again | body | response bodies differ | error | C2/C3 D4 |
| 11-restart-recovery | 31 member can still log in | state | state files differ | error | C2/C3 D8 |
| 12-node-removal | 7 token metadata for removed node | status | 404 != 200 | error | C2/C3 D8 |
| 13-node-removal-auth | 7 node re-registers with its stored token after forget | body | response bodies differ | known-defect | C2/C3 D2 |
| 13-node-removal-auth | 7 node re-registers with its stored token after forget | state | state files differ | known-defect | C2/C3 D2 |
| 13-node-removal-auth | 8 forgotten token works again | status | 503 != 401 | known-defect | C2/C3 D2 |

## Differences of the direct Python reference over HTTP

| scenario | step | kind | detail |
|---|---|---|---|
| (none) | | | |

## INT-1 expected differences

| scenario | step | kind | class | baseline | core | why |
|---|---|---|---|---|---|---|

## Candidate-only C2/C3 scenarios

| scenario | steps | expect not met | unsupported here |
|---|---|---|---|
| c2-01-dfix-auth | 34 | - | - |
| c2-02-dfix-open | 13 | - | - |
| c3-01-focus-routing | 27 | - | ['27 switch latency recorded'] |
| c3-02-heartbeat-token-auth | 18 | - | - |
| c3-03-heartbeat-token-open | 5 | - | - |

GATE PASS
