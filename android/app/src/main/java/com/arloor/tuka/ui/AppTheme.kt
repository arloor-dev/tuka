package com.arloor.tuka.ui

import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.ReadOnlyComposable
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.graphics.Color
import com.arloor.tuka.core.agent.AGENT_MODEL_OPENCODE_GO
import com.arloor.tuka.core.agent.AGENT_MODEL_OPENAI
import com.arloor.tuka.core.util.parseSignedNumber

@Immutable
data class StockColors(
    val background: Color,
    val card: Color,
    val cardVariant: Color,
    val border: Color,
    val textPrimary: Color,
    val textMuted: Color,
    val textSubtle: Color,
    val primary: Color,
    val primaryPressed: Color,
    val primaryContainer: Color,
    val onPrimaryContainer: Color,
    val positive: Color,
    val negative: Color,
    val warning: Color,
    val warningBg: Color,
    val warningBorder: Color,
    val danger: Color,
    val dangerBg: Color,
    val dangerBorder: Color,
    val success: Color,
    val successBg: Color,
    val isDark: Boolean,
)

private val LightStockColors = StockColors(
    background = Color(0xFFF8F9FF),
    card = Color(0xFFFFFFFF),
    cardVariant = Color(0xFFEDF1F7),
    border = Color(0xFFDDE3EB),
    textPrimary = Color(0xFF1B1C1F),
    textMuted = Color(0xFF44474F),
    textSubtle = Color(0xFF6F7785),
    primary = Color(0xFF0B57D0),
    primaryPressed = Color(0xFF0842A0),
    primaryContainer = Color(0xFFDBE2FF),
    onPrimaryContainer = Color(0xFF001A41),
    positive = Color(0xFFC5221F),
    negative = Color(0xFF188038),
    danger = Color(0xFFB3261E),
    dangerBg = Color(0xFFF9DEDC),
    dangerBorder = Color(0xFFF2B8B5),
    success = Color(0xFF146C2E),
    successBg = Color(0xFFDDF7DE),
    warning = Color(0xFF8A4B00),
    warningBg = Color(0xFFFFF4DB),
    warningBorder = Color(0xFFEBC175),
    isDark = false,
)

private val DarkStockColors = StockColors(
    background = Color(0xFF0F1218),
    card = Color(0xFF181C24),
    cardVariant = Color(0xFF232936),
    border = Color(0xFF2E3545),
    textPrimary = Color(0xFFE6E9F0),
    textMuted = Color(0xFFB0B7C4),
    textSubtle = Color(0xFF838C9E),
    primary = Color(0xFF8AB4F8),
    primaryPressed = Color(0xFF669DF6),
    primaryContainer = Color(0xFF1A345D),
    onPrimaryContainer = Color(0xFFD3E3FD),
    positive = Color(0xFFF28B82),
    negative = Color(0xFF81C995),
    danger = Color(0xFFF28B82),
    dangerBg = Color(0xFF3E1C1B),
    dangerBorder = Color(0xFF6E2F2C),
    success = Color(0xFF81C995),
    successBg = Color(0xFF183524),
    warning = Color(0xFFFFC66E),
    warningBg = Color(0xFF382B18),
    warningBorder = Color(0xFF876333),
    isDark = true,
)

val LocalStockColors = staticCompositionLocalOf { LightStockColors }

val Background: Color
    @Composable
    @ReadOnlyComposable
    get() = LocalStockColors.current.background

val Card: Color
    @Composable
    @ReadOnlyComposable
    get() = LocalStockColors.current.card

val CardVariant: Color
    @Composable
    @ReadOnlyComposable
    get() = LocalStockColors.current.cardVariant

val Border: Color
    @Composable
    @ReadOnlyComposable
    get() = LocalStockColors.current.border

val TextPrimary: Color
    @Composable
    @ReadOnlyComposable
    get() = LocalStockColors.current.textPrimary

val TextMuted: Color
    @Composable
    @ReadOnlyComposable
    get() = LocalStockColors.current.textMuted

val TextSubtle: Color
    @Composable
    @ReadOnlyComposable
    get() = LocalStockColors.current.textSubtle

val Primary: Color
    @Composable
    @ReadOnlyComposable
    get() = LocalStockColors.current.primary

val PrimaryPressed: Color
    @Composable
    @ReadOnlyComposable
    get() = LocalStockColors.current.primaryPressed

val PrimaryContainer: Color
    @Composable
    @ReadOnlyComposable
    get() = LocalStockColors.current.primaryContainer

val Positive: Color
    @Composable
    @ReadOnlyComposable
    get() = LocalStockColors.current.positive

val Negative: Color
    @Composable
    @ReadOnlyComposable
    get() = LocalStockColors.current.negative

val Warning: Color
    @Composable
    @ReadOnlyComposable
    get() = LocalStockColors.current.warning

val WarningBg: Color
    @Composable
    @ReadOnlyComposable
    get() = LocalStockColors.current.warningBg

val WarningBorder: Color
    @Composable
    @ReadOnlyComposable
    get() = LocalStockColors.current.warningBorder

val Danger: Color
    @Composable
    @ReadOnlyComposable
    get() = LocalStockColors.current.danger

val DangerBg: Color
    @Composable
    @ReadOnlyComposable
    get() = LocalStockColors.current.dangerBg

val DangerBorder: Color
    @Composable
    @ReadOnlyComposable
    get() = LocalStockColors.current.dangerBorder

val Success: Color
    @Composable
    @ReadOnlyComposable
    get() = LocalStockColors.current.success

val SuccessBg: Color
    @Composable
    @ReadOnlyComposable
    get() = LocalStockColors.current.successBg

@Composable
@ReadOnlyComposable
fun signedNumberColor(input: String?): Color {
    val value = parseSignedNumber(input) ?: return TextPrimary
    return when {
        value > 0 -> Positive
        value < 0 -> Negative
        else -> TextPrimary
    }
}

@Composable
@ReadOnlyComposable
fun signedNumberColor(input: Double?): Color {
    if (input == null || !input.isFinite()) return TextPrimary
    return when {
        input > 0 -> Positive
        input < 0 -> Negative
        else -> TextPrimary
    }
}

@Composable
@ReadOnlyComposable
fun agentModelIconTint(model: String): Color =
    if (model == AGENT_MODEL_OPENAI || model == AGENT_MODEL_OPENCODE_GO) TextPrimary else Color.Unspecified

private val LightColors = lightColorScheme(
    primary = LightStockColors.primary,
    onPrimary = Color.White,
    primaryContainer = LightStockColors.primaryContainer,
    onPrimaryContainer = LightStockColors.onPrimaryContainer,
    secondary = LightStockColors.primary,
    onSecondary = Color.White,
    secondaryContainer = LightStockColors.primaryContainer,
    onSecondaryContainer = LightStockColors.onPrimaryContainer,
    tertiary = LightStockColors.primary,
    onTertiary = Color.White,
    background = LightStockColors.background,
    onBackground = LightStockColors.textPrimary,
    surface = LightStockColors.card,
    onSurface = LightStockColors.textPrimary,
    surfaceVariant = LightStockColors.cardVariant,
    onSurfaceVariant = LightStockColors.textMuted,
    surfaceContainerLowest = Color(0xFFFFFFFF),
    surfaceContainerLow = Color(0xFFF8F9FF),
    surfaceContainer = Color(0xFFFFFFFF),
    surfaceContainerHigh = Color(0xFFF0F4FA),
    surfaceContainerHighest = Color(0xFFE8ECF3),
    outline = LightStockColors.border,
    outlineVariant = Color(0xFFE5EAF0),
    error = LightStockColors.danger,
    onError = Color.White,
    errorContainer = LightStockColors.dangerBg,
    onErrorContainer = LightStockColors.danger,
)

private val DarkColors = darkColorScheme(
    primary = DarkStockColors.primary,
    onPrimary = Color(0xFF062E6F),
    primaryContainer = DarkStockColors.primaryContainer,
    onPrimaryContainer = DarkStockColors.onPrimaryContainer,
    secondary = DarkStockColors.primary,
    onSecondary = Color(0xFF062E6F),
    secondaryContainer = DarkStockColors.primaryContainer,
    onSecondaryContainer = DarkStockColors.onPrimaryContainer,
    tertiary = DarkStockColors.primary,
    onTertiary = Color(0xFF062E6F),
    background = DarkStockColors.background,
    onBackground = DarkStockColors.textPrimary,
    surface = DarkStockColors.card,
    onSurface = DarkStockColors.textPrimary,
    surfaceVariant = DarkStockColors.cardVariant,
    onSurfaceVariant = DarkStockColors.textMuted,
    surfaceContainerLowest = Color(0xFF0B0E14),
    surfaceContainerLow = Color(0xFF141820),
    surfaceContainer = Color(0xFF181C24),
    surfaceContainerHigh = Color(0xFF202632),
    surfaceContainerHighest = Color(0xFF282F3D),
    outline = DarkStockColors.border,
    outlineVariant = Color(0xFF252B38),
    error = DarkStockColors.danger,
    onError = Color(0xFF601410),
    errorContainer = DarkStockColors.dangerBg,
    onErrorContainer = Color(0xFFF9DEDC),
)

@Composable
fun TukaTheme(
    darkTheme: Boolean = isSystemInDarkTheme(),
    content: @Composable () -> Unit,
) {
    val stockColors = if (darkTheme) DarkStockColors else LightStockColors
    CompositionLocalProvider(LocalStockColors provides stockColors) {
        MaterialTheme(
            colorScheme = if (darkTheme) DarkColors else LightColors,
            content = content,
        )
    }
}