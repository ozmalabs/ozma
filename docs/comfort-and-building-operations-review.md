# Comfort and building operations: standards and gaps

**Finding:** The Ozma model can carry comfort through the existing intent,
Physical IR, and evidence lifecycle. It needs an explicit **indoor environmental
quality profile**, not a second control architecture. The largest gaps are
whose comfort is being assessed, whether the model applies, whether the building
controller accepted or is still honoring an override, and what counts as
evidence that an improvement worked.

## What to borrow

| Reference | Add to the profile |
|---|---|
| [ASHRAE Standard 55 scope](https://ashrae.org/technical-resources/standards-and-guidelines/titles-purposes-and-scopes), [ISO 7730](https://www.iso.org/standard/85803.html), [UC Berkeley CBE Thermal Comfort Tool](https://comfort.cbe.berkeley.edu/) | Make a thermal comfort assessment name its method and edition. Distinguish air temperature, radiant conditions, humidity, airflow, clothing and activity; account for local discomfort such as drafts. PMV/PPD are modeled group measures, not a person's report. Adaptive methods have applicability conditions; do not silently substitute one model for another. Use ISO 7726 as a candidate measurement-method reference where qualified. |
| [ISO 17772-1](https://www.iso.org/standard/60498.html), [EN 16798-1](https://www.evs.ee/en/evs-en-16798-1-2019-na-2019-consolidated), [WELL v2](https://v2.wellcertified.com/) | Treat indoor environmental quality as thermal comfort, air quality, light/glare and acoustics, with separately scoped objectives and measurements. Preserve applicability, building use and jurisdiction; a standard or certification category is not a universal default or a personal preference. |
| [ASHRAE 62.1/62.2 scopes](https://ashrae.org/technical-resources/standards-and-guidelines/titles-purposes-and-scopes), [WHO air quality](https://www.who.int/publications/i/item/9789240034228), [WHO environmental noise](https://www.who.int/europe/publications/i/item/9789289053563), [CIE S 026](https://cie.co.at/publications/cie-system-metrology-optical-radiation-iprgc-influenced-responses-light-0) | Keep ventilation, exposure, noise and lighting evidence typed, including units, measurement position and averaging window. CO₂ can be a ventilation proxy in a suitable context; it is not a complete indoor air-quality measurement. CIE S 026 supplies optical metrology, not a universal exposure target. Apply health or regulatory constraints only through the relevant qualified policy. |
| [IEA EBC Annex 79](https://annex79.iea-ebc.org/) | Treat occupant feedback, behaviour and local agency as first-class inputs. Model a zone's occupancy separately from a named person's presence and preferences. Do not infer consent, clothing, activity or personal comfort from occupancy alone. |
| [ASHRAE Guideline 36 and Guideline 13 scopes](https://ashrae.org/technical-resources/standards-and-guidelines/titles-purposes-and-scopes), [ISO 52120-1](https://www.iso.org/standard/65883.html), [BACnet](https://bacnet.org/about-bacnet-committee/) | Borrow tested local sequences, building automation specification/commissioning practices and operation-level point models. Add explicit supervisory authority, effective controller mode, override priority and release/fallback semantics. Do not assume a supervisory outage releases a command or that Ozma can replace a life-safety controller. |
| [Brick](https://brickschema.org/), [Project Haystack](https://project-haystack.org/doc/docHaystack/Equips), [IFC](https://technical.buildingsmart.org/standards/ifc/) | Join building geometry to zones, equipment, points and served spaces using explicit mappings. A BIM quantity is not a live point; a readable BAS point is not necessarily writable or calibrated. |
| [EnergyPlus](https://energyplus.net/), [EPW data dictionary](https://bigladdersoftware.com/epx/docs/24-2/auxiliary-programs/energyplus-weather-file-epw-data-dictionary.html), [Modelica Buildings](https://simulationresearch.lbl.gov/modelica/), [FMI](https://fmi-standard.org/), [BOPTEST](https://ibpsa.github.io/project1-boptest/) | Reuse weather inputs, engineering simulation and controller benchmarking rather than writing a mandatory Ozma thermal solver. Qualify model applicability, calibration, time step and coverage. A simulation benchmark is distinct from a deterministic SDK fixture and from site commissioning. |
| [OpenADR](https://www.openadr.org/specification), [EVO measurement and verification](https://evo-world.org/en/m-v/what-is-m-v), [US DOE M&V Guidelines](https://www.energy.gov/sites/default/files/2024-10/mv_guide_5_0.pdf) | Model grid signals as scoped inputs to already authorized flexibility. For energy savings retain measurement boundary, baseline, weather/occupancy adjustments and reporting window. A lower meter reading is observed use, not by itself verified savings relative to a counterfactual. |
| [UCUM](https://ucum.org/ucum), [Unicode CLDR unit preferences](https://unicode.org/reports/tr35/tr35-general.html#Unit_Preferences) | Keep machine units and quantity kinds separate from locale and identity preferences. Distinguish absolute temperature from a temperature difference. Owner/user preferences can override locale defaults; they do not rewrite stored quantities or fixed interface units. |

These references supply methods and comparison points. Exact editions,
applicability, licenses and selected requirements must be pinned before claiming
compliance or bundling material. Ozma's reference standard need not make every
external standard mandatory.

## Changes to make in the SDK profile

1. **Represent scope and evidence at the occupied location.** A room geometry,
   a thermal/ventilation zone, a thermostat and a person's occupied position are
   not interchangeable. Model sensor placement, calibration and coverage, local
   conditions, actual/predicted occupancy, and representative aggregates.
   Distinguish an occupant saying “I am too warm” from a predicted population
   comfort metric and from a threshold crossing at a remote wall sensor.
2. **Separate objective and governing constraint.** Give temperature, fresh
   air, contaminants, humidity, glare/daylight, noise and energy independent
   predicates with their time windows. An applicable mandatory limit cannot
   be traded away for a lower bill. An outdoor-temperature estimate can answer
   an everyday question without establishing an indoor exposure claim.
3. **Support shared spaces and temporary control.** Preferences belong to
   identities; one preference does not authorize a shared change or rewrite
   another person's comfort intent. Use a declared zone policy for conflicting
   occupants and an overridable default for prioritizing local, reversible
   effects (for example a personal fan or shade). Represent operator holds,
   expiry, precedence and conflict explicitly. Project occupancy at the least
   personal grain sufficient for the decision.
4. **Qualify the supervisory boundary.** Import configured sequence, actual
   mode and effective command separately. Verify mapping, sensor validity and
   actuator response before write enablement. Record write owner, timing and
   priority, authorized override, and how the override is relinquished on
   timeout, disconnect or restart. If a controller retains its last command
   after Ozma disappears, a local release mechanism or bounded non-writing
   deployment must be qualified before depending on automatic fallback.
   Keep local equipment protection and emergency modes independent.
5. **Make verification answer the right question.** A simulator predicts;
   commissioning checks actual sequence and effect; ongoing observations can
   show persistent performance at the measured grain. Use exposure or comfort
   duration, affected zones and coverage where useful rather than only mean
   temperature. Claims about savings need a qualified baseline and comparable
   conditions. Advise, simulate and actuate under separately scoped authority.

## Cross-proposal readiness and acceptance

The current [SDK reference plan](sdk-reference-standard-plan.md) still holds:
shared intent, authority, time and evidence records; optional domain profiles;
deterministic evaluation under a pinned policy; no required interpreter or
thermal solver. The [Physical IR](physical-ir.md) owns frames, materials and
environmental fields; building operation uses that evidence and the existing
intent lifecycle. The [grid example](day-scale-grid-model.md) supplies tariff,
availability or capacity context but does not override indoor constraints.
The [observation store](mesh-observation-store.md) retains qualified evidence,
subject to access and retention. Do not put personal comfort profiles in a
general telemetry export.

Add these tests to the existing fixture sequence rather than blocking the
first smart-switch fixture on HVAC implementation:

- A coarse forecast answers “hot today” immediately. A declared room-comfort
  test uses the required grain, rejects an inapplicable comfort method, and
  distinguishes a measured temperature from occupant feedback.
- Two occupants share a zone and prefer different conditions. Exercise a
  temporary personal override and shared policy without disclosing one
  occupant's profile to another. Celsius/Fahrenheit changes only the user
  projection and interpretation of new inputs, not settled quantities.
- A favorable outdoor temperature coincides with adverse outdoor air evidence
  and a peak-load request. The same comfort intent uses another admissible
  path or surfaces a residual; it does not redefine minimum ventilation or
  count unqualified outside air as equivalent. Record the separate grid and
  building decisions.
- Script high-priority operator control, a stuck damper and loss of Ozma's
  connection. A command receipt does not verify airflow. After reconnect,
  check actual override/release state before reapplying anything.
- Given fixed weather and load inputs, replay identical fixture results for
  the selected protocol and policy. In a separate baseline comparison, lower
  measured energy under changed weather does not automatically prove
  attributable savings. No live building, protocol gateway or simulator is
  needed for these deterministic tests.
