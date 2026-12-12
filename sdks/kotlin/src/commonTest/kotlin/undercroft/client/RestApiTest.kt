package undercroft.client

import io.ktor.client.engine.mock.MockEngine
import io.ktor.client.engine.mock.respond
import io.ktor.client.request.HttpRequestData
import io.ktor.http.HttpHeaders
import io.ktor.http.HttpMethod
import io.ktor.http.HttpStatusCode
import io.ktor.http.content.OutgoingContent
import io.ktor.http.headersOf
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import undercroft.client.Fixtures.KEY
import undercroft.client.Fixtures.POSTCODE
import undercroft.client.Fixtures.UPRN
import undercroft.client.Fixtures.card
import undercroft.client.Fixtures.problem
import undercroft.client.Fixtures.summary
import undercroft.client.model.ReportQuery
import undercroft.client.model.Severity
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

class RestApiTest {
    private val jsonHeaders = headersOf(HttpHeaders.ContentType, "application/json")

    private fun report(severity: String = "AMBER") =
        """{"query":{"postcode":"$POSTCODE","uprn":"$UPRN"},"generated_at":"2026-12-11T09:30:01Z",""" +
            """"precision":"BUILDING_UPRN","coordinates":{"wgs84":{"latitude":51.5,"longitude":-1.5}},""" +
            """"jurisdiction":{"country":"ENGLAND","unsupported_sources":[]},""" +
            """"summary":{"red":0,"amber":1,"info":0,"clear":0,"unavailable":0},"attributions":[],""" +
            """"cards":[${card(severity = severity, extra = ""","unavailable_reason":"A_FUTURE_REASON"""")}]}"""

    @Test
    fun readsAReportWithTheUprnAsAStringAndTheKeyAsABearerToken() = runTest {
        var seen: HttpRequestData? = null
        val client = UndercroftClient(
            "http://localhost:8080",
            apiKey = KEY,
            engine = MockEngine { request ->
                seen = request
                respond(report(), headers = jsonHeaders)
            },
        )

        val response = client.reports.report(POSTCODE, uprn = UPRN).bodyOrThrow()

        val request = assertNotNull(seen)
        assertEquals(UPRN, request.url.parameters["uprn"])
        assertEquals("Bearer $KEY", request.headers[HttpHeaders.Authorization])
        assertEquals(UPRN, response.query.uprn)
        assertEquals(Severity.AMBER, response.cards.single().severity)
    }

    @Test
    fun unknownEnumValuesAndFieldsDecodeInsteadOfFailing() = runTest {
        val client = UndercroftClient(
            "http://localhost:8080",
            engine = MockEngine { respond(report(severity = "PURPLE").replace("\"cards\"", "\"new_field\":1,\"cards\""), headers = jsonHeaders) },
        )

        val card = client.reports.report(POSTCODE).bodyOrThrow().cards.single()

        assertEquals(Severity.UNRECOGNISED, card.severity)
        assertEquals(undercroft.client.model.UnavailableReason.UNRECOGNISED, card.unavailableReason)
    }

    @Test
    fun sendsNoAuthorizationHeaderWithoutAKey() = runTest {
        var seen: HttpRequestData? = null
        val client = UndercroftClient(
            "http://localhost:8080",
            engine = MockEngine { request ->
                seen = request
                respond("""{"sources":[]}""", headers = jsonHeaders)
            },
        )
        client.reports.sources().bodyOrThrow()
        assertFalse(assertNotNull(seen).headers.contains(HttpHeaders.Authorization))
    }

    @Test
    fun savesWithTheUprnAsAJsonStringAndReportsExpiryAsAProblem() = runTest {
        var request: HttpRequestData? = null
        val client = UndercroftClient(
            "http://localhost:8080",
            apiKey = KEY,
            engine = MockEngine {
                request = it
                respond(
                    problem(503, "report-expiring"),
                    HttpStatusCode.ServiceUnavailable,
                    headersOf(
                        HttpHeaders.ContentType to listOf("application/problem+json"),
                        HttpHeaders.RetryAfter to listOf("120"),
                    ),
                )
            },
        )

        val error = assertFailsWith<UndercroftException> {
            client.reports.save(ReportQuery(postcode = POSTCODE, uprn = UPRN)).bodyOrThrow()
        }

        assertEquals("report-expiring", error.slug)
        assertEquals(120L, error.retryAfterSeconds)
        val sent = assertNotNull(request)
        assertEquals(HttpMethod.Post, sent.method)
        val body = (sent.body as OutgoingContent.ByteArrayContent).bytes().decodeToString()
        val sentBody = Json.parseToJsonElement(body).jsonObject
        assertEquals(POSTCODE, sentBody.getValue("postcode").jsonPrimitive.content)
        // A JSON string, not a number.
        assertTrue(sentBody.getValue("uprn").jsonPrimitive.isString)
        assertEquals(UPRN, sentBody.getValue("uprn").jsonPrimitive.content)
        assertNull(error.problem?.detail)
    }
}
