# Infrastructure concept catalog: names, roles, and defaults

**Status: core SDK proposal.** The [Infrastructure Graph IR](infrastructure-graph-ir-proposal.md)
needs a shared vocabulary that lets people describe what a thing is for without
knowing what it is made of, who supplies it, or how it is currently realized.
Use names such as **fan**, **router**, **database**, and **worker** as entry
points to meaning. Bind that meaning to resources and implementation separately.

## What to reuse

| Source | Borrow | Boundary |
|---|---|---|
| [Home Assistant entity domains](https://contributors.home-assistant.io/core/entities/entity-class/) and [fan entity](https://contributors.home-assistant.io/core/entities/fan/) | Familiar equipment and service names; common state and optional operations such as speed, direction and oscillation. | An integration domain is a useful mapping, but its supported features and control API do not define what a fan is. |
| [W3C Web of Things Thing Description](https://www.w3.org/TR/wot-thing-description11/) and [ETSI SAREF](https://saref.etsi.org/core/) | Separate properties, actions and events; relate devices to functions, measurements and services. | A description of an interaction does not establish that an instance supports it or that its state is observable. |
| [Project Haystack equipment](https://project-haystack.org/doc/docHaystack/Equips) and [Brick relationships](https://docs.brickschema.org/brick/relationships.html) | Equipment, points, locations, containment and relationships such as feeding another system. | Keep “is a,” “part of,” “located in,” and “serves” distinct. |
| [NetBox device roles](https://netbox.readthedocs.io/en/stable/models/dcim/devicerole/), [IETF network topology](https://www.rfc-editor.org/rfc/rfc8345.html) and [interface models](https://www.rfc-editor.org/rfc/rfc8343.html) | Separate function from hardware; model nodes, links, termination points and layered topology. | Realization, topology and forwarding evidence remain in Transport and Network IR; a role name proves none of them. |
| [OASIS TOSCA](https://docs.oasis-open.org/tosca/TOSCA-Simple-Profile-YAML/v1.3/os/TOSCA-Simple-Profile-YAML-v1.3-os.html) and [Kubernetes workloads](https://kubernetes.io/docs/concepts/workloads/controllers/) | Composable requirements and capabilities, substitution of implementations, and familiar distinctions among services, workers and jobs. | A Kubernetes object or Terraform module is a realization, not the portable meaning of a service or job. |
| [W3C SKOS](https://www.w3.org/TR/skos-reference/) | Stable concept identifiers, preferred and alternate labels, and explicit mappings between vocabularies. | Adopt the distinctions without requiring RDF on node runtimes. A similar label is not evidence of exact equivalence. |

## Meaning, names, and realization

| Record | Purpose |
|---|---|
| **Concept** | Stable namespaced ID, versioned meaning, localized labels and aliases, broader concepts and relationships. For example, `fan` denotes an airflow-producing role; it does not prescribe a motor, blades, or power source. |
| **Default profile** | Versioned, optional assumptions attached to a concept or narrower profile. Can suggest affordances, physical or operational behavior, and suitable observations. Each assumption has its own ID, source and applicability. |
| **Named role** | Scoped logical ID and human name, with one or more concept references and optional requirements. “Bedside fan” can exist before any device is bound and can survive reassignment. Paths and nicknames are useful for addressing; the resolved ID is what plans pin. |
| **Realization** | A physical unit, virtual resource, service, or subgraph bound to the role. Keep product/model identity, bindings, provider capabilities and observed behavior separately. A device can realize several roles; several resources can jointly realize one role. |

Labels can be chosen by an operator and need not resemble the model, hostname,
vendor or backend kind. Resolve names within a scope, using context such as
room, tenant or graph. If “the fan” could mean multiple roles, return the
candidates or request clarification instead of silently identifying a device.
Renaming a role does not change its identity, and changing its realization does
not rename it. Classification and naming do not convey ownership or permission.

## Inheritance without hardcoded assumptions

Attach defaults through explicitly composed, versioned profiles. **Every
inherited assumption is overridable**, including suggested affordances and
whether the role consumes, produces or does not exchange power. Allow an
override to replace a default, remove it, or mark the instance expectation
unknown. Removing a default does not assert physical absence. Keep the original
default and the override's provenance available for explanation. Where
applicable, narrower profiles can refine broader profiles, model/binding
profiles can refine those, and instance overrides can refine the result. If
equally applicable defaults disagree without an explicit override, retain the
conflict; do not choose by catalog load order.

Keep defaults separate from **hard intent requirements**, verified facts,
capabilities and grants. An operator override can change an expectation but
cannot make a device capable, establish live state, or lift a forced policy
frame. Observations contradicting a default update what the planner knows
without silently altering the concept or authored intent. Treat a default as an
interpretation or ranking aid until the relevant provider or evidence establishes
what is safe to use. If a hard requirement specifies a property, test it
independently of the concept label.

For example, an ordinary fan profile may expect a power input, an actuator and
optional speed control. A fictional realization that manipulates reality to move
air and **generates** power still satisfies the `fan` role. It can override the
assumed power input and actuator mechanism, and expose an independently typed
power-source role. If a plan needs the power output, it still needs evidence for
that output. The same reasoning applies to a router that only forwards through
software or a database realized by several independent services.

## Starter vocabulary to curate

| Family | Initial human-facing concepts |
|---|---|
| Home and building | Fan, light, climate controller, heater, cooler, thermostat, humidifier, vent, switch, outlet, cover/blind, lock, valve, pump, sensor, meter, button, alarm, camera, media player, speaker, display, vacuum, battery, power supply. |
| Network and transport | Interface, attachment, link, segment, bridge, switch, router, gateway, access point, firewall, load balancer, proxy, tunnel endpoint, resolver, address allocator, transport adapter. |
| Compute, data and operations | Host, compute node, controller, worker, virtual machine, workload, service, job, scheduler, database, cache, queue, dataset, volume, replica, backup store, collector, identity provider. |

Treat these as seed concepts, not closed enums or a flat inheritance tree.
Qualify overloaded terms: a physical switch, network switch and controllable
outlet may each be called “switch” in a particular context. Keep native aliases
and record whether an external mapping is exact, broader, narrower, or merely
related. Allow third-party concepts and local names without a core SDK release;
record source versions and licensing before importing datasets.

## Aperture and first acceptance

A reduced profile can keep a preferred name, role ID and relevant affordances
without shipping the whole taxonomy. A wider design or diagnostic profile can
show concepts, inherited assumptions, overrides and their sources. Use the same
deterministic reduction rules as for Transport profiles: pin revisions, retain
dependencies needed to interpret retained defaults, and do not replace omitted
information with inferred facts. Display and intent interpretation can use
concept names even where the current binding is opaque or unobservable.

Exercise three fixtures before freezing SDK shapes: (1) two fan realizations,
one with a power input and one generating power, with the same `fan` role and
distinct evidence; (2) a logical router rebound from an appliance to a virtual
provider while retaining its name and intent, including unresolved forwarding
capability until qualified; (3) a named database service rebound without using
its name as evidence of data compatibility. Include ambiguous labels, explicit
default removal, conflicting defaults, and an unobservable device that remains
discoverable through its role.
