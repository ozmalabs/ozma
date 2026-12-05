# Worked example: a day across the electrical grid

**Status: proposal and deterministic conformance case.** Compose
[Physical IR](physical-ir.md), the [power model](routing/power.md),
[temporal intents](temporal-intents.md) and
[Infrastructure IR](infrastructure-graph-ir-proposal.md). Model each system
once at the grain needed for the question, then carry the grid's effects back
to the same systems. A regional energy-balance view and a feeder constraint
view answer different questions; neither requires modeling every device.

## What each system contributes

| System | Inputs and outputs at the grid boundary | What the grid can change for it |
|---|---|---|
| Nuclear generating station | Published or synthetic export profile, aggregate auxiliary import where relevant, scheduled availability, external dispatch limits. Model it as a grid-facing participant under its own operator. | The model can show whether expected export is needed and the effect of a change in declared availability. Plant-level behavior is outside this fixture. |
| Electric train network | Timetable mapped to traction substations, estimated train movements, station/depot loads, and regeneration when a train and supply section can accept it. | A constrained or unavailable traction supply can affect service availability. Recompute service only with a qualified operator model; a grid flag alone does not determine a timetable change. |
| Business | Hours, occupancy, cooling, equipment and workloads; declared critical loads and tasks that can shift. | Tariffs, outages or constrained supply can change the cost or feasible time of a flexible task, or force reliance on a qualified backup source. |
| House | Weather-driven envelope and cooling load, schedules, appliances, rooftop solar and any local storage. | Account for comfort, permitted export, circuit constraints and whether a particular backup circuit can operate during an outage. |
| Electric car | Location and connection schedule, charger/vehicle limits, battery state, and a desired departure charge. | Charging can move to a lower-load window if the departure requirement still holds. Export requires compatible hardware, authorization and an agreed reserve. |
| Laptop | Workload and charge state; the mains draw belongs to the building/circuit where it is plugged in. | A supply interruption may be invisible until its battery reserve becomes limiting. Report device availability separately from availability of network and work services. |
| Solar generation | Weather and Sun geometry, site orientation/shading, inverter limits and availability, or a supplied production profile. | Local surplus may serve load, charge storage, export, or be curtailed depending on the connection and policy. |
| Stationary battery | State of charge, power/energy limits, efficiency, reserve, availability and eligible circuits or feeders. | A battery can shift energy and shave a peak without generating energy. Reserve and state of charge determine whether it can support a later constraint or outage. |

Model the power infrastructure as scoped buses, feeders, circuits, substations,
connection points, meters and power sources/sinks. Distinguish physical and
electrical connectivity, utility/operator authority, and any islanded mode.
A site's meter and the devices behind it are two views of the same load;
an EV may connect at home and work on the same day, but not be counted at both
for the same interval. Attribute known subloads plus an explicit remainder, or
use the measured total, rather than summing both. Include imports, exports,
unmodeled demand and losses in the applicable boundary. An open mesh link does
not imply an open electrical breaker, or the reverse.

## Run the day at two apertures

1. **Build a baseline.** Pin the day, time zone, weather issue/valid times,
   schedules, graph revision and initial battery states. Use appropriately
   spaced power and energy intervals. For each interval, compute demand,
   available supply, imports/exports and storage flows. Preserve uncertain
   inputs and avoid smoothing away a traction or cooling peak if the decision
   depends on it. Express each battery's end state as its starting energy plus
   charge after losses minus the energy required for discharge. Carry that
   state into the next interval and enforce limits and reserves.
2. **Find the limiting constraint.** Compare net demand and available supply,
   then localize constraints with the network model. A common-bus balance
   cannot establish that a particular feeder can deliver its share, nor can an
   interval-average model certify voltage, protection, transient stability or
   fault behavior. Use a qualified feeder or power-flow model where the
   question requires it; keep an indeterminate result where inputs or model
   capability are missing.
3. **Compare admissible alternatives.** Shift an EV charge, dispatch an
   authorized stationary battery, or move a declared flexible workload.
   Retain requirements such as rail service, cooling/comfort, backup reserves
   and departure charge unless the owner explicitly permits changes. Report
   cost, peak, affected equipment, and uncertainty for each alternative. A
   simulation is a proposal, not authority to dispatch a facility or change
   service. Apply through owners and reassess independently if approved.

Track **what happened at each node**, not only the net regional curve. An
impact record can identify the limiting connection and interval, expected
power available, energy shortfall, cost change, and which requested effects
are satisfied, violated, or unknown. Qualify these as modeled, observed or
verified. A priced or constrained upstream grid can affect a business and a
train differently while a battery-backed laptop remains usable. A later
observation or forecast changes the assessment without rewriting the intent
or the historical baseline.

## Example timeline

- **Morning:** Train traction and business opening raise demand while solar
  output is still low. The car has left home; its charger contributes nothing
  there. Facility generation is represented by the declared export profile.
- **Midday:** Solar output rises and offsets site imports. An eligible battery
  charges and a parked vehicle can charge where connected, subject to local
  feeder capacity. Business and home cooling rise with weather and solar gain.
- **Late afternoon:** The train timetable, cooling demand and reconnecting EV
  can overlap as solar falls. This can overload a feeder even if the wider
  grid has enough supply. Compare limiting charge and discharging a local
  battery against the EV departure requirement and battery reserve.
- **Evening:** Recompute charge and reserve after the earlier decisions.
  Report whether the battery can still cover the intended load, whether the
  EV will meet its next departure, and any remaining effects on the building,
  service, or endpoint. Do not count earlier discharged energy again.

## Deterministic fixture

Use synthetic schedules, weather, availability and power curves; no real
plant or grid connection is needed. Start with a simplified feeder with a
50 kW limit and a one-hour peak interval: 20 kW traction, 12 kW business,
9 kW household, 12 kW EV charging and 2 kW solar production yield **51 kW**
net import, 1 kW over the limit. The laptop's load is already included in the
business total. Shift 4 kW of EV charging to a later qualified interval and
discharge 3 kW from local storage to yield **44 kW** on the constrained feeder.
With 90% discharge efficiency the battery spends about **3.33 kWh** from its
stored energy during that hour; reject the alternative if it breaks reserve
or the shifted charge cannot meet departure. Model the generation station as
an upstream source, not a second subtraction from this feeder's load.

Assert interval and daily balances, no double counting, node-specific impacts,
constraint attribution, and reproducible baseline and alternative traces.
Introduce a cloud forecast update, a missed train observation, and an unavailable
feeder or battery. A forecast update changes the predicted curve; missing
coverage changes what can be concluded; unavailable capacity can invalidate a
previously admissible alternative. Keep the original evidence and decisions
separately replayable. Real forecasts, detailed electrical qualification and
actual dispatch are separate work.

## Disruption case: generation loss and an officially reported emergency

Model a large power failure and a severe incident at the generating station as
separate, related events. A loss of export or telemetry can be observed by the
grid; neither proves an incident at the facility. In this fixture the severe
incident is an explicit input from an authoritative source. Preserve its
source, affected area, effective time, revisions, and any official public
directions. Model grid-service loss, access restrictions and uncertainty as
distinct facts. An official alert may constrain routes and actions; Ozma does
not infer a hazard footprint from the electrical outage or replace emergency
instructions with its own inferred advice.

### Preserve intent, re-resolve fulfillment, and admit changes explicitly

1. **Update the graph.** Record the withdrawn generation, unavailable or
   uncertain feeders, expired observations and new restrictions. Invalidate
   affected plans by their dependencies rather than declaring every node off.
   An upstream outage does not establish that a local island, building circuit
   or battery-powered device stopped.
2. **Re-evaluate the existing intents.** Keep the authored revision and try
   an admissible realization within installed policy. A house can run approved
   critical loads on an eligible local backup circuit; a business can defer
   declared flexible workloads; a laptop can use its battery or an authorized
   offline workflow. Keep reserve, critical-load and access requirements
   explicit. An uncertain grid connection is not permission to energize it.
3. **Apply standing emergency intents where already authorized.** A standing
   intent such as “preserve emergency communications and backup reserve during
   supply loss” can activate from the declared evidence and take precedence
   over routine charging or flexible comfort targets under the effective policy.
   A qualified EV charger can pause or reschedule if policy allows. Report
   unmet departure charge if no admissible schedule remains. If an owner wants
   a different objective or prioritization outside those standing orders, make
   a new intent revision or a separately authorized emergency intent. Do not
   silently alter a hard requirement to turn an unsuccessful outcome green.
4. **Treat other owners' effects as delegated or observed.** The rail operator
   may suspend or revise service; publish that operator's timetable revision
   separately from traction-supply evidence. Ozma can replan a travel intent
   around the available services and official restrictions without moving a
   train. Model the plant only through its grid-facing availability and
   authorized incident reports. This fixture provides no plant operating or
   emergency-control capability.
5. **Recover gradually.** Reassess when supply, authority or official
   restrictions change. Stagger resumption of eligible flexible loads if
   policy requires it; don't assume everything should restart on the first
   positive signal. Preserve the emergency incident, superseded resolutions,
   actions, evidence gaps and current results. An emergency notice can be
   withdrawn without erasing its history or proving each service recovered.

If a mesh partitions, local nodes can continue only their qualified installed
fallbacks under existing authority. A battery estimate or an out-of-date
official restriction retains its time and source; show its staleness rather
than substituting a reassuring guess. Prioritize concise, actionable changes
that actually need attention over one alert for every dependent node.

### Deterministic scenario

Use synthetic incident and grid events with a virtual clock. Verify that a
generation-loss event alone does not produce a reactor incident assertion, and
that an official notice changes relevant route admissibility. Exercise a home
backup circuit with limited reserve, a missed EV departure target, a suspended
train service announced by the rail operator, and a laptop that remains on
battery while its upstream business service is unavailable. Replay a network
partition and recovery. Assert that unchanged intents retain their revisions,
emergency policy acts only within pre-existing authority, hard residuals remain
visible, and new objectives require a separately recorded decision. No live
dispatch, facility procedures or emergency-response modeling is needed.
