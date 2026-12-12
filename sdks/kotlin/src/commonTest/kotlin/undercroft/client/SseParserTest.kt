package undercroft.client

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertNull

class SseParserTest {
    private fun parse(vararg lines: String): List<SseEvent> {
        val parser = SseParser()
        return lines.mapNotNull(parser::line)
    }

    @Test
    fun dropsCommentsAndJoinsDataLines() {
        assertEquals(
            listOf(SseEvent("card", "a\nb")),
            parse(":", "", "event: card", "data: a", "data: b", ""),
        )
    }

    @Test
    fun anEventWithoutANameIsAMessage() {
        assertEquals(listOf(SseEvent("message", "x")), parse("data: x", ""))
    }

    @Test
    fun anEventWithoutDataIsDropped() {
        assertEquals(emptyList(), parse("event: card", ""))
    }

    @Test
    fun anEventCutOffBeforeItsBlankLineIsNeverReturned() {
        val parser = SseParser()
        assertNull(parser.line("event: card"))
        assertNull(parser.line("data: a"))
    }

    @Test
    fun anEventWithTooMuchDataIsRefused() {
        val parser = SseParser()
        val chunk = "data: " + "x".repeat(MAX_SSE_CHARS / 4)
        repeat(4) { parser.line(chunk) }
        assertFailsWith<SseLimitException> { parser.line(chunk) }
    }

    @Test
    fun onlyOneLeadingSpaceIsRemovedFromAValue() {
        assertEquals(listOf(SseEvent("message", " x")), parse("data:  x", ""))
    }
}
