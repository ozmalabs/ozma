package labs.ozma.android

import labs.ozma.android.network.ApprovalDecision
import labs.ozma.android.network.ControllerFleetClient
import labs.ozma.android.network.PowerAction
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ControllerFleetClientTest {

    @Test
    fun parseNodesJsonParsesWrappedObject() {
        val json = """
            {
              "nodes": [
                {
                  "id": "node-1",
                  "name": "lab-workstation-01",
                  "mesh_ip": "10.200.0.10",
                  "hardware_target": "PiKVM / x86_64",
                  "online": true,
                  "active_console": "primary"
                },
                {
                  "id": "node-2",
                  "name": "rack-duo-s",
                  "mesh_ip": "10.200.0.14",
                  "hardware_target": "Milk-V Duo S",
                  "online": false,
                  "active_console": null
                }
              ]
            }
        """.trimIndent()

        val nodes = ControllerFleetClient.parseNodesJson(json)
        assertEquals(2, nodes.size)

        assertEquals("node-1", nodes[0].id)
        assertEquals("lab-workstation-01", nodes[0].name)
        assertEquals("10.200.0.10", nodes[0].meshIp)
        assertEquals("PiKVM / x86_64", nodes[0].hardwareTarget)
        assertTrue(nodes[0].online)
        assertEquals("primary", nodes[0].activeConsole)

        assertEquals("node-2", nodes[1].id)
        assertFalse(nodes[1].online)
        assertNull(nodes[1].activeConsole)
    }

    @Test
    fun parseNodesJsonParsesBareArrayAndCamelCase() {
        val json = """
            [
              {
                "id": "node-3",
                "name": "edge-nanokvm",
                "meshIp": "10.200.0.21",
                "hardwareTarget": "NanoKVM",
                "online": true,
                "activeConsole": "hdmi-0"
              }
            ]
        """.trimIndent()

        val nodes = ControllerFleetClient.parseNodesJson(json)
        assertEquals(1, nodes.size)
        assertEquals("10.200.0.21", nodes[0].meshIp)
        assertEquals("NanoKVM", nodes[0].hardwareTarget)
        assertEquals("hdmi-0", nodes[0].activeConsole)
        assertTrue(ControllerFleetClient.parseNodesJson("").isEmpty())
    }

    @Test
    fun parseApprovalsJsonParsesPendingList() {
        val json = """
            {
              "approvals": [
                {
                  "id": "apr-1",
                  "agent_name": "ozma-agent",
                  "action_summary": "Run systemctl restart nginx",
                  "workstation": "lab-workstation-01",
                  "created_at": "2026-12-01T00:00:00Z"
                }
              ]
            }
        """.trimIndent()

        val approvals = ControllerFleetClient.parseApprovalsJson(json)
        assertEquals(1, approvals.size)
        assertEquals("apr-1", approvals[0].id)
        assertEquals("ozma-agent", approvals[0].agentName)
        assertEquals("Run systemctl restart nginx", approvals[0].actionSummary)
        assertEquals("lab-workstation-01", approvals[0].workstation)
        assertEquals("2026-12-01T00:00:00Z", approvals[0].createdAt)
    }

    @Test
    fun formatsPowerAndApprovalPayloads() {
        val powerOn = JSONObject(ControllerFleetClient.buildPowerActionPayload(PowerAction.POWER_ON))
        assertEquals("power_on", powerOn.getString("action"))

        val powerOff = JSONObject(ControllerFleetClient.buildPowerActionPayload(PowerAction.POWER_OFF))
        assertEquals("power_off", powerOff.getString("action"))

        val reset = JSONObject(ControllerFleetClient.buildPowerActionPayload(PowerAction.RESET))
        assertEquals("reset", reset.getString("action"))

        val cycle = JSONObject(ControllerFleetClient.buildPowerActionPayload(PowerAction.POWER_CYCLE))
        assertEquals("power_cycle", cycle.getString("action"))

        val decision = JSONObject(ControllerFleetClient.buildApprovalDecisionPayload(ApprovalDecision.ALWAYS_ALLOW))
        assertEquals("always_allow", decision.getString("decision"))

        val paused = JSONObject(ControllerFleetClient.buildAgentPausedPayload(true))
        assertTrue(paused.getBoolean("paused"))

        val nodeUri = "ozma-node-enroll://v1/tok_node_12345678/display-stick/ctrl.ozma.local:8443?name=stick-1"
        val onboardUriPayload = JSONObject(ControllerFleetClient.buildNodeOnboardPayload(nodeUri))
        assertEquals("tok_node_12345678", onboardUriPayload.getString("token"))
        assertEquals("display-stick", onboardUriPayload.getString("hardware_target"))
        assertEquals("stick-1", onboardUriPayload.getString("name"))

        val onboardResp = ControllerFleetClient.parseNodeOnboardResponse(
            """{"node_id":"node-9","name":"stick-1","status":"onboarded"}""",
        )
        assertEquals("node-9", onboardResp.nodeId)
        assertEquals("stick-1", onboardResp.name)
        assertEquals("onboarded", onboardResp.status)
    }

    @Test
    fun routePathsMatchControllerApi() {
        assertEquals(
            "/api/v1/nodes/node-1/power/power_on",
            ControllerFleetClient.powerActionPath("node-1", PowerAction.POWER_ON),
        )
        assertEquals(
            "/api/v1/nodes/node-1/power/power_off",
            ControllerFleetClient.powerActionPath("node-1", PowerAction.POWER_OFF),
        )
        assertEquals(
            "/api/v1/nodes/node-1/power/reset",
            ControllerFleetClient.powerActionPath("node-1", PowerAction.RESET),
        )
        assertEquals(
            "/api/v1/nodes/node-1/power/power_cycle",
            ControllerFleetClient.powerActionPath("node-1", PowerAction.POWER_CYCLE),
        )
        assertEquals(
            "/api/v1/nodes/register-phone",
            ControllerFleetClient.registerPhoneNodePath(),
        )
        assertEquals(
            "/api/v1/display/ir",
            ControllerFleetClient.displayIrPath(),
        )
        assertEquals(
            "/api/v1/display/ir",
            ControllerFleetClient.displayIrPath(null),
        )
        assertEquals(
            "/api/v1/display/ir",
            ControllerFleetClient.displayIrPath(""),
        )
        assertEquals(
            "/api/v1/nodes/node-1/display-ir",
            ControllerFleetClient.displayIrPath("node-1"),
        )
        assertEquals(
            "/api/v1/display/ir/action",
            ControllerFleetClient.displayActionPath(),
        )
    }

    @Test
    fun formatsDisplayActionPayloads() {
        val fleetAction = JSONObject(
            ControllerFleetClient.buildDisplayActionPayload(nodeId = null, actionId = "ctrl-action-refresh"),
        )
        assertEquals("ctrl-action-refresh", fleetAction.getString("action_id"))
        assertFalse(fleetAction.has("node_id"))

        val nodeAction = JSONObject(
            ControllerFleetClient.buildDisplayActionPayload(nodeId = "node-1", actionId = "btn-bios"),
        )
        assertEquals("btn-bios", nodeAction.getString("action_id"))
        assertEquals("node-1", nodeAction.getString("node_id"))
    }
}
