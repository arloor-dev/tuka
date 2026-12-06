package com.anonymous.stocknative.nativeapp.core.util

private val STOCK_CODE_REGEX = Regex("^(sh|sz|bj|hk)[a-z0-9]+$")
private val STOCK_CODE_DISPLAY_PREFIX_REGEX = Regex("^(sh|sz|bj|hk)", RegexOption.IGNORE_CASE)
private val PREFIXED_STOCK_CODE_REGEX = Regex("^(sh|sz|bj|hk)([a-z0-9]+)$")
private val DIGIT_ONLY_REGEX = Regex("^\\d+$")

fun normalizeStockCode(input: String): String {
    val normalized = input.trim().lowercase()
    if (normalized.isBlank()) {
        return normalized
    }

    val prefixed = PREFIXED_STOCK_CODE_REGEX.matchEntire(normalized)
    if (prefixed != null) {
        val market = prefixed.groupValues[1]
        val code = prefixed.groupValues[2]
        val normalizedCode = if (market == "hk" && DIGIT_ONLY_REGEX.matches(code) && code.length <= 5) {
            code.padStart(5, '0')
        } else {
            code
        }
        return market + normalizedCode
    }

    if (!DIGIT_ONLY_REGEX.matches(normalized)) {
        return normalized
    }

    return when (normalized.length) {
        6 -> resolveAStockMarketPrefix(normalized) + normalized
        in 1..5 -> "hk" + normalized.padStart(5, '0')
        else -> normalized
    }
}

fun isValidStockCode(input: String): Boolean {
    return STOCK_CODE_REGEX.matches(normalizeStockCode(input))
}

fun stripStockCodePrefixForDisplay(code: String): String {
    val trimmed = code.trim()
    if (trimmed.isBlank()) {
        return trimmed
    }
    val stripped = trimmed.replaceFirst(STOCK_CODE_DISPLAY_PREFIX_REGEX, "")
    return if (stripped.isNotBlank()) stripped else trimmed
}

private fun resolveAStockMarketPrefix(code: String): String {
    return when {
        code.startsWith("43") ||
            code.startsWith("83") ||
            code.startsWith("87") ||
            code.startsWith("88") ||
            code.startsWith("92") -> "bj"

        code.startsWith("0") ||
            code.startsWith("1") ||
            code.startsWith("2") ||
            code.startsWith("3") -> "sz"

        else -> "sh"
    }
}

fun resolveAutoRankDateString(): String {
    val now = java.time.ZonedDateTime.now().minusHours(8).toLocalDate()
    return now.toString()
}
