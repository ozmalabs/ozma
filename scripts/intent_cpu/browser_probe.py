"""Exercise the production Setup bundle with a fixture-only browser origin."""

import os
import shutil
import sys
import tempfile
import threading
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qsl, urlsplit

from edge import PACK
from playwright.sync_api import expect, sync_playwright


def main(root, selection_only=False):
    class Static(SimpleHTTPRequestHandler):
        def translate_path(self, path):
            self.directory = str(root)
            return super().translate_path(
                "/index.html" if path == "/ui/setup" else path.removeprefix("/ui")
            )

    server = ThreadingHTTPServer(("127.0.0.1", 0), Static)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    origin = f"http://127.0.0.1:{server.server_port}"
    graph = (root / "vendor/ocelot/substrate_wasm_bg.wasm").exists()
    devices = [
        {
            "id": "node:" + name.lower(),
            "name": name,
            "type": "node",
            "ports": [{"direction": "source", "media_type": "video"}]
            + ([{"direction": "sink", "media_type": "hid"}] if name != "Orion" else []),
        }
        for name in ["Atlas", "Vega", "Orion"]
    ]
    sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "controller"))
    from routing.intent import BUILTIN_INTENTS

    intents = {key: value.to_dict() for key, value in BUILTIN_INTENTS.items()}
    devices[0]["ports"].append({"media_type": "audio", "direction": "source"})
    devices.extend(
        [
            {
                "name": name,
                "id": identifier,
                "type": "peripheral",
                "ports": [{"media_type": medium, "direction": direction}],
            }
            for name, identifier, medium, direction in [
                ("Lounge TV", "tv:1", "video", "sink"),
                ("Desk Display", "desk", "video", "sink"),
                ("Headphones", "hp", "audio", "sink"),
                ("Desk Keyboard", "kb", "hid", "source"),
            ]
        ]
    )
    checks = []
    contexts = []
    status_reads = []
    validations = []
    discoveries = []
    fixtures = {
        "/api/v1/users/me": {
            "username": "fixture",
            "auth_enabled": False,
            "role": "admin",
        },
        "/api/v1/graph/devices": {"devices": devices},
        "/api/v1/routing/intents": {"intents": intents},
    }
    unexpected = []
    downloads = []

    def serve(route):
        req = route.request
        path = urlsplit(req.url).path
        if req.url == origin + "/api/v1/auth/token" and req.method == "POST":
            return route.fulfill(json={"token": "fixture", "expires_in": 3600})
        if req.url == origin + '/api/v1/intent/capabilities' and req.method == 'GET':
            from intent_graph import StatusCatalogue
            from intent_status import ACTIVITY_APPS
            discoveries.append(req.url)
            resources = {'node:atlas','node:vega','node:orion'}
            if selection_only and len(discoveries) == 1:
                resources.remove('node:vega')
            catalogue = StatusCatalogue('alice',resources,ACTIVITY_APPS).describe()
            if selection_only and len(discoveries) == 7:
                status = catalogue['operations'][0]
                status['facts'] = [fact for fact in status['facts'] if fact['key'] != 'app']
            if selection_only and len(discoveries) == 2:
                for fact in catalogue['operations'][0]['facts']:
                    if fact['key'] == 'latency':
                        fact['unit'] = 'seconds'
            return route.fulfill(json=catalogue)
        if req.url == origin + '/api/v1/intent/validate' and req.method == 'POST':
            from intent_graph import StatusCatalogue
            from intent_status import ACTIVITY_APPS
            catalogue = StatusCatalogue('alice', {'node:atlas','node:vega','node:orion'}, ACTIVITY_APPS)
            steps = catalogue.validate(req.post_data_buffer)
            validations.append(steps)
            if selection_only and len(validations) == 1:
                return route.fulfill(status=400,json={})
            return route.fulfill(json={'schema':'ozma.intent.read/1','valid':True,'steps':len(steps)})
        if (
            req.url
            == "https://fonts.googleapis.com/css2?family=JetBrains+Mono:wght@400;500;600&display=swap"
        ):
            return route.abort()
        if not req.url.startswith(origin + "/") or req.method != "GET":
            unexpected.append((req.method, req.url))
            return route.abort()
        if path.endswith("ozma-gliner-compact.zip"):
            downloads.append(path)
            if len(downloads) == 1:
                return route.fulfill(status=404, body="unavailable")
        if path.startswith("/ui/"):
            return route.continue_()
        if path == "/api/v1/intent/status":
            status_reads.append(req.url)
            params = dict(parse_qsl(urlsplit(req.url).query))
            if selection_only and len(discoveries) == 7:
                node = params['node_id']
                if params.get('projection') == 'apps':
                    assert params['apps'] == 'blender'
                    return route.fulfill(json={'node_id':node, 'desktop_apps':{
                        'evidence':'desktop.system_executable','found':['blender']}})
                assert 'apps' not in params
                return route.fulfill(json={'node_id':node,'last_seen_age_s':2,'remaining_memory':{
                    'latest_age_s':1,'samples':4,'median_bytes':(48 if node == 'atlas' else 16)*10**9}})
            if "apps" in params:
                assert params["apps"] == "blender"
                return route.fulfill(
                    json={
                        "node_id": params["node_id"],
                        "last_seen_age_s": 3,
                        "desktop_apps": {
                            "evidence": "desktop.system_executable",
                            "found": ["blender"],
                        },
                        "remaining_memory": {
                            "latest_age_s": 1,
                            "samples": 4,
                            "median_bytes": (32 if params["node_id"] == "vega" else 16)
                            * 10**9,
                        },
                    }
                )
            if len(status_reads) == 2 and not selection_only:
                return route.fulfill(status=404, json={})
            if req.url.endswith("node_id=vega"):
                return route.fulfill(
                    json={
                        "node_id": "vega",
                        "remaining_memory": {
                            "latest_age_s": 2,
                            "samples": 5,
                            "median_bytes": 16_000_000_000,
                        },
                        "tcp_connect": {
                            "latest_success_age_s": 1,
                            "current": {"successes": 5, "median_ms": 7.5},
                        },
                        "last_seen_age_s": 90 if len(status_reads) in (5, 6) else 3,
                        "node_usage": {
                            "cpu_usage": {
                                "latest_age_s": 1,
                                "samples": 6,
                                "median_pct": 41.5,
                            }
                        },
                    }
                )
            return route.fulfill(
                json={
                    "node_id": "atlas",
                    "last_seen_age_s": 4,
                    "node_usage": {
                        "cpu_usage": {
                            "latest_age_s": 2,
                            "samples": 12,
                            "latest_pct": 97,
                            "median_pct": 94,
                            "previous_pct": 40,
                            "elevated": True,
                            "warning_pct": 85,
                        },
                        "ram_usage": {
                            "latest_age_s": 1,
                            "samples": 1,
                            "latest_pct": 99,
                        },
                        "gpu_usage": {
                            "latest_age_s": 55,
                            "samples": 5,
                            "latest_pct": 100,
                        },
                    },
                    "tcp_connect": {
                        "latest_age_s": 3,
                        "latest_success_age_s": 4,
                        "current": {"successes": 10, "failures": 1, "median_ms": 24},
                        "previous": {"successes": 11, "failures": 0, "median_ms": 10},
                    },
                }
            )
        if path == "/api/v1/intent/context":
            contexts.append(req.url)
            if len(contexts) > 1:
                return route.fulfill(status=403, json={})
            return route.fulfill(
                json={
                    "origin_device_id": None,
                    "location": None,
                    "active_device_id": "atlas",
                    "focus_history": [
                        {
                            "evidence": "controller.active_node_changed",
                            "from_node_id": "vega",
                            "to_node_id": "atlas",
                        }
                    ],
                    "routes": {
                        "evidence": "stream_router.active",
                        "active_route_count": 2,
                    },
                }
            )
        if path == "/api/v1/routing/feasibility":
            params = dict(parse_qsl(urlsplit(req.url).query))
            checks.append(params)
            return route.fulfill(
                json={
                    **params,
                    "feasible": {"video": True, "audio": False, "hid": False},
                }
            )
        return route.fulfill(json=fixtures.get(path, {}))

    with sync_playwright() as pw:
        browser = pw.chromium.launch(
            executable_path=os.getenv("CHROMIUM"),
            args=[
                "--disable-gpu",
                "--disable-gpu-compositing",
                "--disable-software-rasterizer",
            ],
        )
        page = browser.new_page()
        page.add_init_script(
            'Object.defineProperty(navigator,"deviceMemory",{value:Number(sessionStorage.getItem("testMemory")||8)}); Object.defineProperty(navigator,"hardwareConcurrency",{value:8})'
        )
        page.on("pageerror", lambda e: print("error", e))
        page.route("**/*", serve)
        page.goto(origin + "/ui/setup")
        text = page.locator("#setup-intent-text")
        preview = page.locator("#intent-preview")
        text.fill("control another computer with keyboard and mouse")
        expect(preview).to_contain_text("Local model preview", timeout=15000)
        page.context.set_offline(True)
        text.fill("Move documents between computers")
        expect(preview).to_contain_text("Files and transfer", timeout=15000)
        expect(preview).to_contain_text("MiniLM estimate")
        expect(preview).to_contain_text("No route is suggested")
        page.context.set_offline(False)
        if graph:
            text.fill("Watch Atlas while controlling Vega")
            expect(preview).to_contain_text("Ocelot grammar")
        def visit(account):
            fixtures["/api/v1/users/me"].update(id=account, auth_enabled=True)
            page.goto(origin + "/ui/setup")
            page.get_by_label("Password").fill("fixture")
            page.get_by_role("button", name="Sign in").click()
            if graph:
                page.get_by_text("Rooms and personal names", exact=True).click()

        if selection_only:
            assert graph
            visit("alice")
            text.fill("Find a computer among Atlas and Vega for mapping with under 50% CPU usage ranked by lowest latency")
            compare = preview.get_by_role("button", name="Compare computers", exact=True)
            expect(compare).to_be_enabled()
            expect(preview).not_to_contain_text("Orion")
            assert not discoveries
            compare.click()
            expect(preview).to_contain_text('does not offer this comparison')
            assert not status_reads
            assert not validations
            compare.click()
            expect(preview).to_contain_text('does not offer this comparison')
            assert len(discoveries) == 2 and not validations and not status_reads
            compare.click()
            expect(preview).to_contain_text('could not validate this comparison')
            assert not status_reads
            compare.click()
            expect(preview).to_contain_text("Lowest eligible TCP connection time: Vega")
            assert len(status_reads) == 2
            assert len(discoveries) == 4
            text.fill("Find a computer with Unlisted installed ranked by most free memory")
            app = preview.get_by_role("checkbox", name="Also ask opted-in Linux desktops")
            app.check()
            compare.click()
            expect(preview).to_contain_text('does not offer this comparison')
            assert len(discoveries) == 5 and len(validations) == 2 and len(status_reads) == 2
            text.fill("Find a computer with Blender installed ranked by most free memory")
            expect(preview).to_contain_text("blender installed")
            expect(app).not_to_be_checked()
            app.check()
            compare.click()
            expect(preview).to_contain_text("Most remaining memory: Vega")
            assert len(status_reads) == 5
            assert all("apps=blender" in url for url in status_reads[2:])
            compare.click()
            expect(preview).to_contain_text('Most remaining memory: Atlas')
            assert len(validations[-1]) == 10
            assert len(set(status_reads[5:])) == 6
            page.get_by_role("combobox", name="“Here” in this tab").select_option("desk")
            for device in ["desk", "node:vega"]:
                page.get_by_label("Device to describe").select_option(device)
                page.get_by_label("Room", exact=True).fill("Studio")
                page.get_by_role("button", name="Apply to preview").click()
            text.fill("List computers in this room")
            expect(preview).to_contain_text("Loaded inventory: 1 computer — Vega")
            text.fill("List computers in this room then count them then multiply the result by 2")
            expect(preview).to_contain_text("Step 2 → calculate · Result: 2")
            text.fill("List computers then multiply the count by 4")
            expect(preview).to_contain_text("Step 1 → count → calculate · Result: 12")
            text.fill("List computers and list displays then count them")
            expect(preview).to_contain_text("Which earlier result")
            text.fill("Find a computer in this room with lowest latency")
            expect(preview).to_contain_text("Compare this room: Vega (node:vega)")
            expect(preview).not_to_contain_text("Atlas")
            text.fill("Show Vega in this room")
            expect(preview).to_contain_text("Vega → Desk Display")
            assert len(status_reads) == 11
            assert not unexpected, unexpected
            browser.close()
            server.shutdown()
            server.server_close()
            print("Selection browser probe passed")
            return
        page.get_by_text("Local preview model:", exact=False).click()
        picker = page.get_by_label("Load GLiNER compact ZIP")
        with tempfile.TemporaryDirectory(dir=PACK) as temp:
            bad = Path(temp) / "bad.zip"
            shutil.copyfile(PACK / "ozma-gliner-compact.zip", bad)
            with bad.open("r+b") as corrupted:
                corrupted.write(b"bad")
            picker.set_input_files(bad)
            expect(page.get_by_text("Could not verify", exact=False)).to_be_visible()
        assert not downloads
        page.get_by_label("Save in this browser").check()
        picker.set_input_files(PACK / "ozma-gliner-compact.zip")
        active = page.get_by_text("Local preview model: GLiNER compact", exact=True)
        expect(active).to_be_visible(timeout=30000)
        page.reload()
        expect(active).to_be_visible(timeout=30000)
        active.click()
        expect(page.get_by_text("Pack saved in this browser.")).to_be_visible()
        assert not downloads
        page.context.set_offline(True)
        for phrase, labels in [
            ("Why is the screen flickering?", ["Troubleshooting"]),
            ("Which devices are connected?", ["Status and inventory"]),
            ("How do I control Atlas?", ["Instructions"]),
            (
                "Watch Atlas and record the session",
                ["Multiple tasks", "Routing", "Recording and capture"],
            ),
            (
                "Restart Atlas then control Vega",
                ["Sequence", "Power management", "Routing", "Depends on 1"],
            ),
            (
                "When I arrive, show Atlas on Desk Display",
                ["Conditional", "Automation", "Routing"],
            ),
            ("Watch Atlas or control Vega", ["Alternative", "Routing"]),
            ("Give Sam access to Atlas", ["Access and sharing"]),
            ("Change the screen resolution", ["Configuration"]),
            ("Copy documents from Atlas to Vega", ["Files and transfer"]),
            ("Launch my calendar", ["Application task"]),
            ("Compare the two displays", ["Planning and comparison"]),
            ("Write a Python function", ["Programming"]),
            ("Summarize this article", ["Writing and language"]),
            ("Calculate 24 * 43", ["Calculation", "Result: 1032"]),
            ("What is 16 ÷ 0?", ["Division by zero is undefined"]),
            (
                "List displays",
                ["Loaded inventory: 2 displays", "Lounge TV", "Desk Display"],
            ),
            ("List computers", ["Loaded inventory: 3 computers", "Atlas, Vega, Orion"]),
            ("List audio outputs", ["Loaded inventory: 1 audio output", "Headphones"]),
            (
                "List devices and calculate 4 + 5 then restart Vega",
                ["Result: 9", "Depends on 1, 2"],
            ),
            ("Calculate 2 + 3 or calculate 6 + 7", ["Choose an alternative first"]),
            ("Calculate 6 * 7 + 8", ["Use two integers"]),
            (
                "Find out why my gaming PC is slow, compare its current performance with yesterday, and move my session to the workstation if necessary.",
                [
                    "Conditional",
                    "1. Troubleshooting",
                    "2. Planning and comparison",
                    "Depends on 1",
                    "3. Routing",
                    "Depends on 2",
                    "Condition unresolved: if necessary",
                ],
            ),
            ("What is the capital of Japan?", ["Information request"]),
            (
                "Compose a letter or a short story",
                ["Alternative", "Writing and language"],
            ),
            ("Move documents between computers", ["Unclassified request"]),
            ("florble", ["Unclassified request"]),
        ]:
            text.fill(phrase)
            categories = preview.get_by_label("Task classification")
            for label in labels:
                expect(categories).to_contain_text(label, timeout=15000)
            expect(preview).to_contain_text("No route is suggested")
            expect(preview).not_to_contain_text("Suggested graph intent")
            expect(preview.get_by_role("button")).to_have_count(0)
        assert not contexts and not checks
        text.fill("Send keyboard to Atlas")
        expect(preview).to_contain_text("Suggested control for Atlas", timeout=10000)
        for phrase in [
            "Watch Atlas and control Ghost"
            if graph
            else "Watch Atlas and control Vega",
            "Never control Atlas",
            "Control Ghost",
            "Do not control Atlas",
            "Control Atlas",
        ]:
            text.fill(phrase)
            expect(preview).to_contain_text(
                "Suggested control"
                if phrase == "Control Atlas"
                else "No route is suggested"
            )
        if graph:
            text.fill("Let me glance at Atlas while controlling Vega")
            expect(preview).to_contain_text("Ocelot + GLiNER compact")
            expect(preview.get_by_role("listitem").nth(0)).to_contain_text(
                "Atlas · preview"
            )
            expect(preview.get_by_role("listitem").nth(1)).to_contain_text(
                "Vega · control"
            )
            for source, target in [("Atlas", "Vega"), ("Vega", "Atlas")]:
                text.fill(f"Watch {source} and control {target}")
                items = preview.get_by_role("listitem")
                expect(items).to_have_count(2)
                expect(items.nth(0)).to_contain_text(f"{source} · observe")
                expect(items.nth(1)).to_contain_text(f"{target} · control")
            for phrase in [
                "Watch Atlas while controlling Orion",
                "Watch Atlas and control Atlas",
                "Watch Atlas and control Ghost",
                "Watch Atlas and do not control Vega",
            ]:
                text.fill(phrase)
                expect(preview).to_contain_text("No route is suggested")
                expect(preview.get_by_role("listitem")).to_have_count(0)
            text.fill("Send video from Atlas to Lounge TV and keep audio unchanged")
            expect(preview).to_contain_text("Keep unchanged: audio")
            expect(preview).to_contain_text("Atlas → Lounge TV")
            page.get_by_role("combobox", name="“Here” in this tab").select_option(
                "desk"
            )
            text.fill("Put it on Lounge TV")
            expect(preview).to_contain_text("Which device should provide")
            text.fill("Show Atlas here")
            expect(preview).to_contain_text("Atlas → Desk Display")
            expect(preview).to_contain_text("Request origin: Desk Display")
            preview.get_by_role(
                "button", name="Follow up on this video preview"
            ).click()
            text.fill("No, Lounge TV instead")
            expect(preview).to_contain_text("Atlas → Lounge TV")
            expect(preview).to_contain_text("Source from the preview")
            text.fill("Sound through Headphones")
            expect(preview).to_contain_text("Atlas → Headphones")
            text.fill("Put Vega there")
            expect(preview).to_contain_text("Vega → Desk Display")
            text.fill("Send input from here to it")
            expect(preview).to_contain_text("No route is suggested")
            page.get_by_role("button", name="Clear context").click()
            text.fill("Sound through Headphones")
            expect(preview).to_contain_text("Which device should provide")
            for bad_request in [
                "Send video from Atlas to Headphones",
                "Send audio from Atlas to Headphones and keep audio unchanged",
                "Send video from Atlas to Lounge TV and route input from Desk Keyboard to Orion",
            ]:
                text.fill(bad_request)
                expect(preview).to_contain_text("No route is suggested")
                expect(preview.get_by_role("button")).to_have_count(0)
            text.fill(
                "Send video from Atlas to Lounge TV, route audio from Atlas to Headphones and send input from Desk Keyboard to Vega"
            )
            expect(preview.get_by_role("listitem")).to_have_count(3)
            assert not checks
        page.context.set_offline(False)
        if graph:
            preview.get_by_role("button", name="Check stream paths").click()
            expect(preview).to_contain_text("Path found")
            expect(preview).to_contain_text("No path")
            assert sorted(checks, key=lambda x: x["intent"]) == [
                {"source": "kb", "destination": "node:vega", "intent": "control"},
                {
                    "source": "node:atlas",
                    "destination": "hp",
                    "intent": "fidelity_audio",
                },
                {"source": "node:atlas", "destination": "tv:1", "intent": "observe"},
            ]
            assert not contexts
            context_button = page.get_by_role("button", name="Check controller context")
            context_button.click()
            expect(page.get_by_text("Controller focus: Atlas")).to_be_visible()
            expect(
                page.get_by_text("Active controller streams: 2", exact=False)
            ).to_be_visible()
            text.fill("Put it on Lounge TV")
            expect(preview).to_contain_text("Which device should provide")
            page.get_by_role("button", name="Use Atlas as the video source").click()
            expect(preview).to_contain_text("Atlas → Lounge TV")
            expect(preview).to_contain_text(
                "Video source chosen from controller context"
            )
            page.get_by_role("button", name="Use Vega as the video source").click()
            expect(preview).to_contain_text("Vega → Lounge TV")
            text.fill("Send input from Desk Keyboard to it")
            expect(preview).to_contain_text("No route is suggested")
            page.get_by_role("button", name="Clear context").click()
            context_button.click()
            expect(
                page.get_by_text("Controller context unavailable", exact=False)
            ).to_be_visible()
            expect(page.get_by_text("Controller focus: Atlas")).to_have_count(0)
            assert contexts == [origin + "/api/v1/intent/context"] * 2
            page.get_by_text("Rooms and personal names", exact=True).click()
            expect(page.get_by_text("Save device settings", exact=True)).to_have_count(
                0
            )
            page.get_by_label("Device to describe").select_option("tv:1")
            page.get_by_label("Room", exact=True).fill("Studio")
            page.get_by_role("button", name="Apply to preview").click()
            page.get_by_label("Device to describe").select_option("node:atlas")
            page.get_by_label("Personal name", exact=True).fill("workstation")
            page.get_by_role("button", name="Apply to preview").click()
            text.fill("Show my workstation in Studio")
            expect(preview).to_contain_text("Your device alias: Atlas")
            expect(preview).to_contain_text("Your room assignment: Lounge TV")
            page.get_by_label("Device to describe").select_option("desk")
            page.get_by_label("Room", exact=True).fill("Studio")
            page.get_by_role("button", name="Apply to preview").click()
            expect(preview).to_contain_text("Which display in Studio")
            preview.get_by_role("button", name="Desk Display (desk)").click()
            expect(preview).to_contain_text("Atlas → Desk Display")
            reply = page.get_by_label("Reply to preview")
            reply.fill("And sound through Headphones")
            reply.press("Enter")
            expect(preview).to_contain_text("Atlas → Headphones")
            reply.fill("And sound through Ghost")
            reply.press("Enter")
            expect(preview).to_contain_text("Preview unchanged")
            expect(preview).to_contain_text("Atlas → Headphones")
            reply.fill("Actually, leave the sound alone")
            reply.press("Enter")
            expect(preview).to_contain_text("Keep unchanged: audio")
            expect(preview).to_contain_text("Atlas → Desk Display")
            expect(preview.get_by_role("listitem")).to_have_count(1)
            expect(preview).to_contain_text("Removed: audio: Atlas → Headphones")
            assert len(checks) == 3

            def send_reply(phrase):
                reply.fill(phrase)
                reply.press("Enter")

            def expect_routes(*routes):
                items = preview.get_by_role("listitem")
                expect(items).to_have_count(len(routes))
                for route in routes:
                    expect(items.filter(has_text=route)).to_have_count(1)

            original = ("Atlas → Desk Display", "Vega → Lounge TV")
            swapped = ("Atlas → Lounge TV", "Vega → Desk Display")
            text.fill("Show Atlas on Desk Display and Vega on Lounge TV")
            expect_routes(*original)
            send_reply("Swap the screens")
            expect_routes(*swapped)
            send_reply("undo that last change")
            expect_routes(*original)
            send_reply("redo")
            expect_routes(*swapped)
            send_reply("Move Atlas to Desk Display")
            expect(preview).to_contain_text("Preview unchanged")
            expect(preview).not_to_contain_text("Could not check this reply")
            expect_routes(*swapped)
            send_reply("Remove Vega")
            expect_routes("Atlas → Lounge TV")
            send_reply("Move Atlas to Desk Display")
            expect_routes("Atlas → Desk Display")
            send_reply("Remove Atlas")
            expect_routes()
            preview.get_by_role("button", name="Undo", exact=True).click()
            expect_routes("Atlas → Desk Display")
            send_reply("And sound through Headphones")
            expect_routes("Atlas → Desk Display", "Atlas → Headphones")
            expect(
                preview.get_by_role("button", name="Redo", exact=True)
            ).to_be_disabled()
            assert len(checks) == 3
            assert len(contexts) == 2
        select = page.get_by_role("combobox", name="Provider")
        select.select_option("mini")
        text.fill("Control Atlas")
        expect(preview).to_contain_text("Local model preview")
        expect(preview).not_to_contain_text("GLiNER")
        select.select_option("auto")
        expect(page.get_by_text("Local trial:", exact=False)).to_be_visible(
            timeout=30000
        )
        page.evaluate('sessionStorage.setItem("testMemory","2")')
        page.reload()
        page.get_by_text("Local preview model:", exact=False).click()
        if graph:
            text.fill("Show my workstation in Studio")
            expect(preview).to_contain_text("No route is suggested")
        expect(page.get_by_text("Automatic kept MiniLM", exact=False)).to_be_visible(
            timeout=20000
        )
        page.evaluate('''async () => {
          const cache = await caches.open('ozma-intent-packs-v1')
          const [key] = await cache.keys()
          await cache.put(key, new Response('corrupt'))
          sessionStorage.setItem('testMemory','8')
        }''')
        page.reload()
        page.get_by_text("Local preview model:", exact=False).click()
        expect(page.get_by_text("Saved pack failed verification", exact=False)).to_be_visible()
        expect(page.get_by_text("Local preview model: Bundled MiniLM")).to_be_visible()
        text.fill('Control Atlas')
        expect(preview).to_contain_text('Local model preview')
        assert not downloads
        page.get_by_role("button", name="Remove saved pack").click()
        expect(picker).to_be_enabled()
        assert not page.evaluate("caches.has('ozma-intent-packs-v1')")
        download = page.get_by_role("button", name="Download from controller")
        download.click()
        expect(page.get_by_text("Could not download", exact=False)).to_be_visible()
        download.click()
        expect(active).to_be_visible(timeout=30000)
        assert len(downloads) == 2
        page.reload()
        expect(page.get_by_text("Local preview model: Bundled MiniLM")).to_be_visible()
        assert len(downloads) == 2

        visit("alice")
        text.fill("Why is Atlas slow, compare its latency with yesterday")
        check = preview.get_by_role("button", name="Check node status")
        expect(check).to_be_enabled()
        expect(preview).to_contain_text("Older history is unavailable")
        assert not status_reads
        check.click()
        expect(preview).to_contain_text("Change: +14.00 ms")
        expect(preview).to_contain_text("Elevated median usage: CPU (≥85%)")
        expect(preview).to_contain_text("Previous minute 40%")
        expect(preview).to_contain_text("Too few samples")
        expect(preview).to_contain_text("No recent node data: GPU")
        expect(preview).to_contain_text("Some connection checks failed")
        expect(preview).to_contain_text("4s ago")
        check.click()
        expect(preview).to_contain_text("Status unavailable")
        expect(preview).not_to_contain_text("Change: +14.00 ms")
        expect(preview).not_to_contain_text("Elevated median usage")
        text.fill("Is Atlas or Vega online?")
        expect(preview).to_contain_text("Alternative")
        expect(check).to_have_count(0)
        text.fill("Which computers are online?")
        expect(check).to_be_disabled()
        assert status_reads == [origin + "/api/v1/intent/status?node_id=atlas"] * 2
        if graph:
            page.get_by_role("combobox", name="“Here” in this tab").select_option(
                "desk"
            )
            text.fill(
                "If Atlas is overloaded and Vega is available, suggest moving my session there."
            )
            expect(preview).to_contain_text("matching live picture")
            text.fill("If Atlas is overloaded and Vega is online, show Vega here")
            both = preview.get_by_role("button", name="Check both nodes")
            expect(both).to_be_enabled()
            assert len(status_reads) == 2
            both.click()
            expect(preview).to_contain_text("Vega → Desk Display")
            expect(preview).to_contain_text("CPU 94% ≥ 85%")
            assert sorted(status_reads[2:]) == [
                origin + "/api/v1/intent/status?node_id=" + name
                for name in ("atlas", "vega")
            ]
            both.click()
            expect(preview).to_contain_text("Both nodes need recent controller contact")
            expect(preview.get_by_role("listitem")).to_have_count(0)
            text.fill("Between Atlas and Vega, show whichever has lower CPU usage here")
            expect(preview).to_contain_text("Compare Atlas and Vega")
            assert len(status_reads) == 6
            both.click()
            expect(preview).to_contain_text("Vega → Desk Display")
            expect(preview).to_contain_text("Atlas 94%, Vega 41.5%")
            text.fill("Show Vega here only if its CPU usage is below 42%")
            preview.get_by_role("button", name="Check condition").click()
            expect(preview).to_contain_text("Vega → Desk Display")
            assert len(status_reads) == 9 and status_reads[-1].endswith("node_id=vega")
            text.fill("Show Vega here only if its CPU usage is below 41.5%")
            expect(preview).to_contain_text("below 41.5%")
            preview.get_by_role("button", name="Check condition").click()
            expect(preview).to_contain_text("The threshold was not met")
            expect(preview.get_by_role("listitem")).to_have_count(0)
            for node in ["node:atlas", "node:vega"]:
                page.get_by_label("Device to describe").select_option(node)
                page.get_by_label("Room", exact=True).fill("Office")
                page.get_by_role("button", name="Apply to preview").click()
            text.fill(
                "Find an available computer in the office with at least 16 GB of free memory, less than 50% CPU utilisation and the lowest network latency."
            )
            compare = preview.get_by_role("button", name="Compare room computers")
            expect(compare).to_be_enabled()
            assert len(status_reads) == 10
            compare.click()
            expect(preview).to_contain_text(
                "Lowest eligible TCP connection time: Vega (7.5 ms)"
            )
            expect(preview).to_contain_text("Atlas (node:atlas): Excluded")
            expect(preview.get_by_role("listitem")).to_have_count(0)
            assert len(status_reads) == 12
            text.fill(
                "Show a computer in Office with under 50% CPU usage and lowest latency here"
            )
            expect(preview).to_contain_text("Compare Office:")
            compare.click()
            expect(preview).to_contain_text("Vega → Desk Display")
            text.fill(
                "Find a computer in Office with (under 50% CPU usage or under 40% GPU load) and under 10 ms latency ranked by most free memory"
            )
            expect(preview).to_contain_text("(< 50% CPU OR < 40% GPU) AND < 10 ms")
            compare.click()
            expect(preview).to_contain_text("Most remaining memory: Vega")
            expect(preview.get_by_role("listitem")).to_have_count(0)
            text.fill(
                "Find a computer in Office for video editing, prefer under 50% CPU usage"
            )
            expect(preview).to_contain_text("Goal: video editing")
            expect(preview).to_contain_text("Prefer < 50% CPU")
            compare.click()
            expect(preview).to_contain_text(
                "Ranked confirmed preference matches. Most remaining memory: Vega"
            )
            text.fill(
                "Find a computer in Office for video editing, prefer a dedicated GPU"
            )
            expect(preview).to_contain_text("Dedicated GPU (declared)")
            text.fill(
                "Find a computer in Office for video editing with Blender installed"
            )
            app_check = page.get_by_role(
                "checkbox", name="Also ask opted-in Linux desktops"
            )
            expect(app_check).not_to_be_checked()
            compare.click()
            expect(preview).to_contain_text("Incomplete evidence")
            assert all("apps=" not in url for url in status_reads)
            app_check.check()
            compare.click()
            expect(preview).to_contain_text("desktop reported blender executable")
            expect(preview).to_contain_text("Most remaining memory: Vega")
            assert len([url for url in status_reads if "apps=" in url]) == 2
            text.fill(
                "Find a computer in Office for video editing with Blender installed and a dedicated GPU"
            )
            expect(preview).to_contain_text("blender installed (declared or observed)")
            expect(app_check).not_to_be_checked()
            compare.click()
            expect(preview).to_contain_text("Incomplete evidence")
            for name, gpu in [("node:atlas", "false"), ("node:vega", "true")]:
                page.get_by_label("Device to describe").select_option(name)
                page.get_by_label("Installed apps", exact=True).fill("Blender, Krita")
                gpu_picker = page.get_by_role(
                    "combobox", name="Dedicated GPU", exact=True
                )
                gpu_picker.select_option(value=gpu)
                expect(gpu_picker).to_have_value(gpu)
                page.get_by_role("button", name="Apply to preview").click()
            compare.click()
            expect(preview).to_contain_text("Most remaining memory: Vega")
            expect(preview).to_contain_text("user-declared dedicated GPU: no")
            text.fill("Find a computer in Office for cartography with Blender installed and a dedicated GPU")
            expect(preview).to_contain_text("using only your explicit criteria")
            compare.click()
            expect(preview).to_contain_text("Unique match: Vega")
            text.fill("Find a computer in Office for cartography with Blender installed")
            compare.click()
            expect(preview).to_contain_text("Multiple matches")
            page.get_by_text("Activity goals", exact=True).click()
            page.get_by_label("Activity name").fill("Animation")
            page.get_by_label("Rank by").select_option("latency")
            page.get_by_label("Required filters").fill("under 60% CPU usage")
            page.get_by_label("Preferred filters").fill("at least 16 GB of free memory")
            page.get_by_role("button", name="Save activity").click()
            text.fill("Find a computer in Office for animation")
            expect(preview).to_contain_text("Goal: animation")
            expect(preview).to_contain_text("Prefer ≥ 16 GB remaining")
            compare.click()
            expect(preview).to_contain_text("Lowest eligible TCP connection time: Vega")
            page.get_by_role("button", name="Edit animation").click()
            page.get_by_label("Required filters").fill("under 40% CPU usage")
            page.get_by_role("button", name="Save activity").click()
            expect(preview).to_contain_text("< 40% CPU")
            expect(preview).not_to_contain_text(
                "Lowest eligible TCP connection time: Vega"
            )
            compare.click()
            expect(preview).to_contain_text("No computer met all requirements")
            assert len(checks) == 3
            page.get_by_label("Device to describe").select_option("tv:1")
            page.get_by_label("Room", exact=True).fill("Studio")
            page.get_by_role("button", name="Apply to preview").click()
            page.get_by_role("button", name="Save device settings").click()
            expect(
                page.get_by_text("Saved for this account", exact=False)
            ).to_be_visible()
            for account, expected in [
                ("bob", "No route is suggested"),
                ("alice", "Atlas → Lounge TV"),
            ]:
                visit(account)
                page.get_by_text("Activity goals", exact=True).click()
                expect(page.get_by_role("button", name="Edit animation")).to_have_count(
                    int(account == "alice")
                )
                text.fill("Show Atlas in Studio")
                expect(preview).to_contain_text(expected)
            page.get_by_role("button", name="Edit animation").click()
            page.get_by_role("button", name="Delete activity").click()
            expect(page.get_by_role("button", name="Edit animation")).to_have_count(0)
            page.get_by_role("button", name="Forget device settings").click()
            expect(preview).to_contain_text("No route is suggested")
        browser.close()
        server.shutdown()
        server.server_close()
        assert not unexpected, unexpected
        print("Setup browser probe passed")


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve(), "--selection-only" in sys.argv[2:])
