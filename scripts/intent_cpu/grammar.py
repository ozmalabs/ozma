"""Build Ocelot productions; the native grammar evaluates every proposal."""

from substrate_rs import Substrate

DEVICES = ("Atlas", "Vega")
ACTIONS = ("observe", "preview", "desktop", "control")


def eq(key, value=True):
    return {
        "type": "Eq",
        "a": {"type": "Attr", "node": {"type": "Var", "name": "source"}, "key": key},
        "b": {"type": "Lit", "value": value},
    }


def any_of(*items):
    return {"type": "Or", "items": list(items)}


def build(scoped=False, compose=False, guard=False, clauses=False):
    graph = Substrate()
    for action in ACTIONS:
        # Minimal lexical baseline, shared constraint checks across all providers.
        lexical = {
            "observe": any_of(eq("watch"), eq("monitor")),
            "preview": any_of(eq("preview"), eq("thumbnail")),
            "desktop": eq("desktop"),
            "control": any_of(eq("control"), eq("keyboard"), eq("mouse")),
        }[action]
        if scoped and action == "control":
            lexical = any_of(lexical, eq("controlling"))
        video = any_of(eq("see"), eq("show"), eq("watch"), eq("monitor"))
        inputs = any_of(
            eq("type"), eq("keyboard"), eq("mouse"), eq("control"), eq("controlling")
        )
        if compose and action == "desktop":
            lexical = any_of(lexical, {"type": "And", "items": [video, inputs]})
        if compose and action == "observe":
            lexical = any_of(lexical, {"type": "And", "items": [video, eq("hear")]})
        if clauses:
            if action == "observe":
                lexical = any_of(
                    lexical,
                    eq("watching"),
                    eq("monitoring"),
                    eq("observe"),
                    eq("read-only"),
                )
            if action == "control":
                lexical = any_of(lexical, eq("keystrokes"))
        for mode, evidence in [
            ("lexical", lexical),
            ("prediction", eq("prediction", action)),
        ]:
            checks = [evidence, eq("silently", False), eq("untouched", False)]
            if scoped:
                checks.extend([eq("single_target"), eq("single_mention")])
            if guard:
                checks.extend([eq("unbound_clause", False), eq("without_sound", False)])
            if clauses:
                checks.extend([eq("no", False), eq("instead", False)])
                if action in ("control", "desktop"):
                    checks.append(eq("read-only", False))
            if compose:
                checks.extend(
                    eq(word, False) for word in ("never", "don't", "mute", "silence")
                )
                if action == "control":
                    checks.append({"type": "Not", "arg": video})
                if action in ("preview", "observe"):
                    checks.append(
                        any_of({"type": "Not", "arg": inputs}, eq("without"), eq("not"))
                    )
                if action in ("control", "preview"):
                    checks.append(eq("hear", False))
            if action in ("control", "desktop"):
                hid_evidence = [
                    eq("has_hid"),
                    eq("not", False),
                    eq("without", False),
                    any_of(
                        *(
                            eq(t)
                            for t in (
                                "control",
                                "controlling",
                                "keyboard",
                                "mouse",
                                "desktop",
                                "interactively",
                                "type",
                            )
                        )
                    ),
                ]
                if clauses:
                    hid_evidence[-1] = any_of(hid_evidence[-1], eq("keystrokes"))
                checks.extend(hid_evidence)
            graph.add_production(
                {
                    "src": {"type": "Mention", "var": "source"},
                    "edge_type": mode,
                    "tgt": {"type": action, "var": "target"},
                    "where": {"type": "And", "items": checks},
                    "weight": {"type": "Lit", "value": 1.0},
                    "provenance": "ozma:cpu-probe-v1",
                }
            )
    return graph


def query(graph, text, blocked, answers, scoped=False, devices=DEVICES):
    # Input adapter: record token presence, fixture capabilities and model output.
    words = text.lower().replace(",", " ").split()
    tokens = [
        "silently",
        "untouched",
        "watch",
        "monitor",
        "preview",
        "thumbnail",
        "desktop",
        "control",
        "controlling",
        "keyboard",
        "mouse",
        "not",
        "without",
        "interactively",
        "type",
    ]
    result = {}
    tokens.extend(["see", "show", "hear", "never", "don't", "mute", "silence"])
    tokens.extend(
        [
            "no",
            "instead",
            "watching",
            "monitoring",
            "observe",
            "keystrokes",
            "read-only",
        ]
    )
    for device in devices:
        if device.lower() not in words:
            continue
        local = words
        if scoped:
            clauses = " ".join(words).split(" while ")
            local = next(c.split() for c in clauses if device.lower() in c.split())
        attrs = {w: w in local for w in tokens}
        attrs.update(
            unbound_clause=any(
                not any(d.lower() in part.split() for d in devices)
                and any(
                    w in part.split()
                    for w in (
                        "control",
                        "controlling",
                        "watch",
                        "monitor",
                        "preview",
                        "desktop",
                    )
                )
                for part in " ".join(words).replace(" while ", " and ").split(" and ")
            ),
            without_sound="without sound" in " ".join(words)
            or "without audio" in " ".join(words),
            single_target=sum(d.lower() in local for d in devices) == 1,
            single_mention=words.count(device.lower()) == 1,
            device=device,
            has_hid=device != blocked,
            prediction=(answers or {}).get(device, ["none"])[0],
        )
        src = graph.add_node("Mention", attrs)
        moves = graph.admissible_moves(
            src,
            "lexical" if answers is None else "prediction",
            [(a, {}) for a in ACTIONS],
        )
        result[device] = [a for a, _, _ in moves]
    return result
