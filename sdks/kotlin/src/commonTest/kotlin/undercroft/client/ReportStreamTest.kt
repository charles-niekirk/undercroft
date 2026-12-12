package undercroft.client

import io.ktor.client.engine.mock.MockEngine
import io.ktor.client.engine.mock.MockRequestHandleScope
import io.ktor.client.engine.mock.respond
import io.ktor.client.request.HttpRequestData
import io.ktor.client.request.HttpResponseData
import io.ktor.http.ContentType
import io.ktor.http.HttpHeaders
import io.ktor.http.HttpStatusCode
import io.ktor.http.headersOf
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.toList
import kotlinx.coroutines.test.runTest
import undercroft.client.Fixtures.KEY
import undercroft.client.Fixtures.POSTCODE
import undercroft.client.Fixtures.UPRN
import undercroft.client.Fixtures.card
import undercroft.client.Fixtures.event
import undercroft.client.Fixtures.problem
import undercroft.client.Fixtures.summary
import undercroft.client.model.Severity
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertIs
import kotlin.test.assertNotNull

class ReportStreamTest {
    private fun client(handler: suspend MockRequestHandleScope.(HttpRequestData) -> HttpResponseData) =
        UndercroftClient("http://localhost:8080/", apiKey = KEY, engine = MockEngine(handler))

    private fun MockRequestHandleScope.sse(body: String) = respond(
        content = body,
        headers = headersOf(HttpHeaders.ContentType, "text/event-stream"),
    )

    private fun MockRequestHandleScope.problemResponse(status: HttpStatusCode, slug: String, vararg headers: Pair<String, String>) =
        respond(
            content = problem(status.value, slug),
            status = status,
            headers = headersOf(
                HttpHeaders.ContentType to listOf(ContentType.parse("application/problem+json").toString()),
                *headers.map { (k, v) -> k to listOf(v) }.toTypedArray(),
            ),
        )

    @Test
    fun yieldsCardsThenTheSummaryAndSendsTheKeyAndQuery() = runTest {
        var seen: HttpRequestData? = null
        val client = client { request ->
            seen = request
            sse(":\n\n" + event("card", card()) + ":\n\n" + event("summary", summary()))
        }

        val events = client.streamReport(POSTCODE, UPRN).toList()

        assertEquals(2, events.size)
        val first = assertIs<ReportStreamEvent.Card>(events[0])
        assertEquals(Severity.AMBER, first.card.severity)
        assertNotNull(first.card.details)
        val last = assertIs<ReportStreamEvent.Summary>(events[1])
        assertEquals(UPRN, last.summary.query.uprn)
        assertEquals(listOf("environment.noise"), last.summary.cardIds)

        val request = assertNotNull(seen)
        assertEquals("/v1/report/stream", request.url.encodedPath)
        assertEquals(POSTCODE, request.url.parameters["postcode"])
        assertEquals(UPRN, request.url.parameters["uprn"])
        assertEquals("Bearer $KEY", request.headers[HttpHeaders.Authorization])
        assertEquals("text/event-stream", request.headers[HttpHeaders.Accept])
    }

    @Test
    fun aStreamThatEndsWithoutASummaryIsAFailedReport() = runTest {
        val client = client { sse(event("card", card())) }
        assertFailsWith<IncompleteStreamException> { client.streamReport(POSTCODE).toList() }
    }

    @Test
    fun anErrorEventThrowsItsProblem() = runTest {
        val client = client { sse(event("card", card()) + event("error", problem(500, "internal"))) }
        val error = assertFailsWith<UndercroftException> { client.streamReport(POSTCODE).toList() }
        assertEquals("internal", error.slug)
        assertEquals(500, error.status)
    }

    @Test
    fun aRefusalBeforeTheStreamCarriesItsRetryAfter() = runTest {
        val client = client { problemResponse(HttpStatusCode.TooManyRequests, "rate-limited", HttpHeaders.RetryAfter to "7") }
        val error = assertFailsWith<UndercroftException> { client.streamReport(POSTCODE).toList() }
        assertEquals(429, error.status)
        assertEquals("rate-limited", error.slug)
        assertEquals(7L, error.retryAfterSeconds)
    }

    @Test
    fun aSuccessThatIsNotAnEventStreamIsRejected() = runTest {
        val client = client {
            respond("<html>login</html>", headers = headersOf(HttpHeaders.ContentType, "text/html"))
        }
        val error = assertFailsWith<UnexpectedResponseException> { client.streamReport(POSTCODE).toList() }
        assertEquals("text/html", error.contentType)
    }

    @Test
    fun aLineOverTheLimitFailsTheStream() = runTest {
        val client = client { sse("data: " + "x".repeat(MAX_SSE_CHARS + 1) + "\n\n") }
        assertFailsWith<SseLimitException> { client.streamReport(POSTCODE).toList() }
    }

    @Test
    fun stoppingEarlyEndsTheFlowWithoutASummary() = runTest {
        val client = client { sse(event("card", card()) + event("card", card("a.b")) + event("summary", summary())) }
        val first = client.streamReport(POSTCODE).first()
        assertIs<ReportStreamEvent.Card>(first)
    }

    @Test
    fun skipsEventsItDoesNotKnow() = runTest {
        val client = client { sse(event("future", "{}") + event("summary", summary())) }
        val events = client.streamReport(POSTCODE).toList()
        assertEquals(1, events.size)
        assertIs<ReportStreamEvent.Summary>(events.single())
    }

    @Test
    fun anUnknownSeverityDoesNotFailTheStream() = runTest {
        val client = client { sse(event("card", card(severity = "PURPLE")) + event("summary", summary())) }
        val card = assertIs<ReportStreamEvent.Card>(client.streamReport(POSTCODE).toList().first())
        assertEquals(Severity.UNRECOGNISED, card.card.severity)
    }
}
