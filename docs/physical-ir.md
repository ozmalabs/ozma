# Physical IR: an aperture-aware model of the world

**Status: SDK proposal.** Physical IR is the physical-world profile of
[Infrastructure IR](infrastructure-graph-ir-proposal.md). It extends the
[physical environment draft](routing/environment.md) beyond rooms, racks and
buildings to land, terrain, roads, mobile objects, regions and Earth-scale
reference frames. **The whole world must be representable; no mesh has to
represent or load the whole world.** Keep enough shared semantics to join what
different systems know without asserting what they have not observed.

## Sufficient for the question

Following graphic equalisation, every result represents the world at a
particular grain. The goal is **enough detail for the decision in context**.
Choose the aperture from the user's question, place and time, and the
consequences of getting the answer wrong. A coarse result can be decisive;
more precision is useful when it could change the answer or the next action.

“Will it be hot today?” can be answered directly from an ordinary local
forecast and the user's context: for example, “Yes, around 32 °C this
afternoon.” It does not need a building simulation, a universal threshold for
“hot,” or a list of every unknown. “Will this room overheat while the windows
stay shut?” may need indoor measurements and a thermal model. A cooling
capacity decision can demand finer inputs again. State assumptions or
uncertainty when they materially change the answer. Ask or refine only when the
existing grain cannot resolve the decision; do not return `unknown` just
because a more detailed analysis is possible.

Record the grain, context, method and evidence so the answer can be inspected
or refined. Keep the user-facing answer proportional to the question. A grain
that answers “hot today” does not automatically qualify a precise room-load
claim or an actuation decision.

## The physical model

| Dimension | Representable facts |
|---|---|
| **Spatial extent** | Earth and regions; parcels and sites; land, terrain, water and air volumes; buildings, floors, rooms and fixtures. A region can be represented by a name, boundary, surface, volume or referenced dataset, with explicit coverage and resolution. |
| **Physical entities and state** | Stable identities for objects including doors, sensors, vehicles and roads. Pose, motion, geometry, material, surface, articulation and environmental properties are optional typed facts, not requirements for existence. Physical state can be observed, inferred, planned or simulated; keep those separate. |
| **Relations and connectivity** | Containment, overlap, attachment, adjacency, intersections and crossings. Roads have connected segments, lanes and traversal constraints where known. Spatial proximity does not prove a road connection, RF path, electrical connection, access right or ownership. |
| **Reference frames** | Named frames and sourced transforms joining Earth-referenced coordinates to site, building, room and device frames. Record units, axes, horizontal and vertical datum where applicable, time validity, resolution and uncertainty. Represent moving frames and discontinuities explicitly. A local mesh can use a local frame with no Earth registration. |
| **Time and evidence** | Retain the geometry or state version, effective and observation times, source and coverage, and an uncertainty or tolerance appropriate to the claim. A survey, design drawing, live position and prediction can coexist for one subject. |
| **Environmental fields** | Scalar, vector or tensor quantities over space and time: weather, air and ocean temperature, currents, wind, pressure, and electric or electromagnetic fields. Bind units, frame, spatial/depth and temporal resolution, coverage and uncertainty. Support measured, inferred, modeled and forecast values. |
| **Astronomical and climate context** | Time scales and civil calendars; observer-relative Sun and Moon position, illumination and derived events; large-scale conditions such as El Niño/ENSO, with source, index, region and time window. A regional climate indicator is not a local forecast. |
| **Physical events and hazards** | Earthquakes, landslides, flooding, storms and other events with reported location, time or interval, footprint, magnitude/intensity where applicable, source and revisions. Separate observed events, susceptibility maps, forecasts and modeled impacts. |

Geometry and topology are complementary. A road network from a map can answer
which segments connect without providing a precise lane surface. A detailed
scene scan may show a crossing without establishing a traversable connection.
Likewise a mapped door, an open latch, and a grant to pass through the door
are separate facts. Keep legal boundaries and access entitlement attributable
to their sources; do not infer them from physical boundaries alone.

## Environmental data at different apertures

Environmental data does not have to be expanded into a graph node for every
sample. Reference versioned external field datasets or bounded tiles, time
series, surveys and event feeds. A field profile declares coordinates, units,
vertical/depth reference, grid or sampling support, and permitted interpolation
or aggregation. Keep forecast issue time, valid time and ingestion time
separate; revised forecasts should not overwrite what was available when a
plan ran. For Sun/Moon calculations, pin the time scale, observer location,
ephemeris or calculation model and, where relevant, horizon/refraction
assumptions. Apply civil time zone rules only where the intended outcome uses
civil time. Refer to data where needed rather than shipping climate or terrain
catalogs to every node.

Different scales can constrain different decisions: building materials affect
indoor RF propagation; a local storm forecast can inform an outdoor operation;
landslide susceptibility can inform a road plan; ocean temperature and
currents can inform a marine route. A scientific model can combine those facts
with other qualified inputs, but a forecast, hazard map or missing report does
not by itself establish a physical event or an access restriction.

## Aperture, composition, and the digital twin

The [W3/P2 workspace plan](project-plan.md#w--services-applications-and-terminals)
uses this model for real objects. Maintain separate physical and presentation
frames: a virtual spare DIMM dragged into a slot changes a scenario, not the
observed installation or allocatable capacity. Promote an intent only after
rechecking compatibility and authorization, then reconcile against rediscovery.

A node can carry only `room:hall` and a relation to its building, while a site
planner holds survey geometry and an external provider supplies terrain or
roads. Partitions may be by site, region, spatial tile, time or subject scope.
Reference bounded external datasets, retain stable identities and frame
bindings across levels of detail, and load finer representations only when a
decision needs them. Preserve the aperture, source and extent of each view.
A missing frame transform, hidden shape, or unobserved feature is not a zero
coordinate, empty region, or evidence of absence.

Expose the connection from **physical entity → observed state → intent →
approved effect → new observations**. A digital twin is this living,
evidence-linked view of a physical subject, with explicit limits, rather than
only a mesh, scene file, or simulation. An observed or simulated property
never authorizes physical actuation by itself. Link control paths and receipts
through Infrastructure IR; use the [device-state evidence model](device-state-evidence.md)
for uncertain or independently changed physical state. Store selected change
history in the [observation store](mesh-observation-store.md).

For example, a facilities intent might say “give this contractor access to
the loading area from the delivery gate between 9 and 11.” The plan can use a
road segment, gate, parcel boundary, building entrance and local controller
without loading city geometry or exposing an exact vehicle track. If road
closure evidence or the gate's state is stale, qualify the resulting claim.
A planned route is not observed movement, and a valid route is not a grant
to drive a vehicle or open a gate.

## Interop and existing Ozma IRs

| Reference | Role in the Physical IR |
|---|---|
| [OGC WKT coordinate reference systems](https://www.ogc.org/standards/wkt-crs/) and [ROS REP 105](https://www.ros.org/reps/rep-0105.html) | Reuse standard CRS descriptions and explicit Earth, map and local moving-frame boundaries. Keep source frame and transform provenance when projecting. |
| [OGC CityGML](https://www.ogc.org/standards/citygml/) and [buildingSMART IFC](https://technical.buildingsmart.org/standards/ifc/) | Import city, terrain, building and equipment semantics at the available detail. Preserve external IDs and design versus as-built evidence. |
| [ASAM OpenDRIVE](https://www.asam.net/standards/detail/opendrive/) | Map supported road, lane and junction geometry and topology. Static map data does not establish current traffic, closures or control capability. |
| [OGC 3D Tiles](https://www.ogc.org/standards/3dtiles/) and [OpenUSD](https://openusd.org/release/intro.html) | Reference streamed spatial assets or composed scene geometry. Keep identities, coverage, state, and provenance in Physical IR; a renderable asset is one representation. |
| [OGC SensorThings](https://www.ogc.org/standards/sensorthings/) | Map location, observed property and feature of interest into attributed observation records. A sensor and the physical subject it observes need not share an identity. |
| [CF Conventions](https://cfconventions.org/), [Copernicus Marine](https://marine.copernicus.eu/), [NOAA ENSO](https://www.climate.gov/enso) and [USGS event feeds](https://earthquake.usgs.gov/fdsnws/event/1/) | Reuse field metadata and variable semantics, reference marine/weather and climate datasets, and map event IDs and revisions. Classify the source and analysis before admitting its data for a decision. |

Display IR renders a projection and can refer to physical entities or frames;
it remains the authority for presentation semantics. Device IR and logical
Transport and Network IR can bind to physical ports, mounts, sites or routes
without treating a geometric relation as proof of control or connectivity.
Keep cross-domain effects such as RF propagation or thermal load as versioned
analyses with explicit inputs and uncertainty, rather than universal
consequences of drawing a floor plan.

## Worked example: import a building plan and plan Wi-Fi

1. **Import and qualify the plan.** Map an IFC or supported drawing to floors,
   spaces, walls, openings and candidate mounting points. Verify drawing scale,
   units, floor elevation and frame alignment. Keep original artifact references.
   Distinguish known wall assemblies and materials from defaults or unknowns;
   a line on a plan alone does not establish thickness or RF loss. Design and
   as-built observations can disagree and must remain distinguishable.
2. **Express the outcome.** For example, “provide office coverage for these
   client types in these rooms, with reliable roaming and a capped AP budget.”
   Define relevant bands, coverage and capacity criteria (e.g. signal and
   signal-to-interference/noise thresholds), where and when they apply, and what
   evidence qualifies. Include permitted AP placements, backhaul and PoE,
   regulatory limits, neighboring interference or unknowns, and client/radio
   capabilities. Traffic isolation is a separate Network IR requirement.
3. **Generate and explain candidates.** Use an identified propagation model,
   such as an appropriate [ITU-R P.1238](https://www.itu.int/rec/R-REC-P.1238/en)
   indoor profile or a qualified site model. Relate material and assembly
   properties to attenuation by frequency with source and uncertainty. Compare
   placement, band, channel and power candidates. Return predicted coverage,
   contention and roaming risks, limiting assumptions and suggested survey
   points. Rough geometry can help choose survey locations without certifying
   the specified coverage. Record the model, versions and inputs used.
4. **Survey, apply and verify.** Import location-tagged measurements to test
   the model, update inferred parameters explicitly, and distinguish prediction
   from measured RF and observed client performance. Only installed, authorized
   changes count as applied. Reassess with later surveys or observed changes;
   the coverage intent can stay fixed while layout, AP configuration or
   predicted performance changes.

## Worked example: solar loading and window advice

**“On how many days of an average year does the north facade's solar load
exceed available cooling capacity?”** Bind the facade to a surveyed frame and
orientation; do not assume the hemisphere from the word “north.” Distinguish
incident solar irradiance from the heat gain delivered to the conditioned
zones. A qualified thermal model can take solar position, weather, shading,
glazing and wall assemblies, thermal storage, internal loads and ventilation
as inputs. Compare like quantities and boundaries: facade-attributable heat
gain against a stated capacity allocation, or total zone load including that
gain against available zone cooling at the same conditions. Equipment nameplate
capacity alone is not evidence of delivered capacity.

Define the weather baseline (for example a named typical meteorological year,
or an average over a pinned set of historical years), local calendar, interval
size and rule for counting a day. “Three days” is meaningful only with those
choices and model coverage; report the affected times/zones, contribution of
the facade, assumptions and uncertainty. Record it as a modeled assessment,
not an observed building failure. Where useful, compare with a modeled shaded
facade without treating the counterfactual as a measurement.

**“When should I open the windows this afternoon so I'll be comfortable?”**
This is an advisory intent with a time window. Resolve “comfortable” from the
user's preference or a declared comfort profile. Combine current indoor
measurements and window state with the forecast (temperature, humidity, solar
gain, wind and rain), building and ventilation behavior, and applicable outdoor
air quality, noise and access constraints. Compare opening at candidate times,
staying closed, or other admissible options. Return a useful window and a reason,
including when to reassess if a forecast or indoor condition changes. For
example, a fixture might yield “Open from 3:30 to 4:15 if outdoor air remains
cooler and air quality stays acceptable.” Those times are derived results, not
defaults. If the evidence cannot meaningfully distinguish the options, state
what is uncertain rather than giving a precise time.

The same building facts support both queries, at different apertures and time
scales. The historical assessment pins climate inputs and model versions; the
advice pins the forecast issue/valid times and fresh local observations. A
request for advice authorizes no window motion. A separate intent to actuate a
window would use the same analysis, then go through its own admission and
physical effect verification.

### From advice to continuous building control

The [comfort and building operations review](comfort-and-building-operations-review.md)
defines the proposed indoor environmental quality profile, occupancy and
measurement boundaries, and supervisory commissioning and release checks.

With a qualified building model, sufficient observations and authorized
actuators, Ozma can maintain a standing intent such as **“keep occupied rooms
comfortable and use as little energy as practical.”** Express comfort ranges,
air-quality and ventilation requirements, operating hours, manual overrides
and hard limits separately from ranked preferences such as energy use, peak
demand, daylight and quiet. If the owner permits a tradeoff between comfort
and energy, record its bounds and priority rather than assuming one wins.

Resolve that intent across windows, shades, ventilation, fans, airflow
controls and HVAC as a coordinated system. For example, shade a sunlit facade
before increasing cooling; use suitable outside air when conditions permit;
otherwise use mechanical ventilation and cooling as appropriate. Consider
coupled zones and shared equipment over the relevant horizon. Keep equipment
limits, local interlocks and existing controller ownership in force. Apply
through authorized interfaces rather than assuming Ozma can take over every
thermostat.

Use a closed loop: observe current state and forecast, compare admissible
actions, apply within delegated authority, check the effects, and reassess.
A qualified model-predictive controller is one option; a simpler policy can
be sufficient. Account for delayed effects, minimum run or dwell times and
manual changes to avoid fighting local controllers or occupants. If data,
model coverage or actuators are lost, use a qualified fallback within its
scope and report remaining unmet requirements. Measure comfort and energy
where evidence permits; predicted savings and command receipts do not prove
those outcomes. A forecast update can change the control sequence while the
standing intent stays fixed.

## First deterministic acceptance slice

The [day-scale grid example](day-scale-grid-model.md) extends these fixtures
to buildings, rail, vehicles, storage and generation interacting over a day.

Use fixtures for an Earth reference, a small site and parcel, a road segment,
a moving vehicle, and a building with a room and controlled door. Join a local
position to the site frame with a pinned transform; reject an incompatible
datum or stale moving-frame transform. Project the same site as a coarse
containment view and a detailed route view. Assert that IDs survive projection,
the coarse view cannot certify lane or door clearance, and a missing transform
does not invent a position. Verify that a simulated route never becomes an
observed traversal or permission to actuate. Use fixed coordinates, clocks and
provider doubles; live maps, surveying, rendering and hardware qualification
are separate work.

Add a Wi-Fi planning fixture with a small building plan, two candidate AP
placements, one known wall assembly and one unknown assembly. Pin a propagation
model and deterministic sample points. Check that a wall/material or interference
change alters the derived coverage or uncertainty without changing the intent;
that the plan reports uncertain coverage where the unknowns are material; and
that importing survey evidence updates the assessment without relabeling the
old prediction as measured. An environmental fixture should also preserve the
difference between a forecast valid time, an observed event and a historical
plan's evidence cutoff.

Use synthetic weather years and a bounded zone model for solar and ventilation
fixtures. Define a known three-day exceedance case, vary orientation/shading or
available cooling, and check exact day counts and attribution under the pinned
model. Use a virtual afternoon with competing ventilation windows and a
forecast update. Verify conditional advice, a no-benefit case, and an unknown
result for materially insufficient input. Advice must not emit an actuator
command. These tests exercise semantics, not the predictive accuracy of a real
building model.

Extend the thermal fixture to a standing building intent with two coupled
zones and shared cooling. Test a sunny forecast, a later ventilation window,
a manual override and loss of an actuator. Verify that admissible plans retain
air-quality and equipment limits, that settling time and dwell are respected,
and that the same intent can shift from coordinated control to a narrower
qualified fallback. Compare modeled savings separately from recorded effects.

Add a three-grain comparison: a local forecast answers “hot today”; the same
forecast alone cannot establish indoor comfort; a qualified zone model can
assess a specified load threshold. If more detail cannot change the scoped
answer, return it without asking for more inputs. If missing detail can change
the answer, return a conditional result or name the evidence gap.

## X1 measured layout exercise

Use a measured room and two synthetic power readings. Bind measurements to
coordinate frames, observation times, units and uncertainty. Compare incremental
recomputation with a full layout and daily energy calculation.

Inject an outdated calibration, a missing interval and daylight-saving
transition. Preserve unknowns and quantify coverage in the reported total.
Require an independent approved fixture and observed restoration before
extending a recommendation to equipment control.
