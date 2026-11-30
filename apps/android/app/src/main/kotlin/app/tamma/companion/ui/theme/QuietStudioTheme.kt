package app.tamma.companion.ui.theme

import android.os.Build
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.ColorScheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.dynamicDarkColorScheme
import androidx.compose.material3.dynamicLightColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Immutable
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.sp

/** Semantic status & diff colors verified for WCAG AA contrast (>= 4.5:1 text) in light & dark. */
@Immutable
data class StatusPalette(
    val working: Color,
    val approval: Color,
    val input: Color,
    val done: Color,
    val diffAddBg: Color,
    val diffDelBg: Color,
    val diffAddFg: Color,
    val diffDelFg: Color,
)

/** "Quiet Studio": low-chroma neutrals, colour reserved strictly for semantic status. */
object QuietStudio {
    val Teal = Color(0xFF5EC4B6)
    val TealDeep = Color(0xFF1F7A70)
    val Amber = Color(0xFFE5A64B)
    val Danger = Color(0xFFE5675B)

    val StatusDark = StatusPalette(
        working = Color(0xFF6CB2FF),
        approval = Color(0xFFF5A64B),
        input = Color(0xFFC89BFF),
        done = Color(0xFF5BD492),
        diffAddBg = Color(0xFF123526),
        diffDelBg = Color(0xFF3E181B),
        diffAddFg = Color(0xFF9DF0BE),
        diffDelFg = Color(0xFFFFB4B8),
    )

    val StatusLight = StatusPalette(
        working = Color(0xFF1558B0),
        approval = Color(0xFFA64B00),
        input = Color(0xFF6B2FB3),
        done = Color(0xFF146C43),
        diffAddBg = Color(0xFFE6F6EC),
        diffDelBg = Color(0xFFFCE8E8),
        diffAddFg = Color(0xFF0E4F30),
        diffDelFg = Color(0xFF8C1D18),
    )

    @Composable
    fun statusPalette(darkTheme: Boolean = isSystemInDarkTheme()): StatusPalette =
        if (darkTheme) StatusDark else StatusLight

    val Dark: ColorScheme = darkColorScheme(
        primary = Teal,
        onPrimary = Color(0xFF00201C),
        secondary = Color(0xFF9AA4B2),
        tertiary = Amber,
        background = Color(0xFF0F1115),
        onBackground = Color(0xFFE6E8EB),
        surface = Color(0xFF161A20),
        onSurface = Color(0xFFE6E8EB),
        surfaceVariant = Color(0xFF212630),
        onSurfaceVariant = Color(0xFFA9B1BC),
        outline = Color(0xFF3A4250),
        error = Danger,
    )

    val Light: ColorScheme = lightColorScheme(
        primary = TealDeep,
        onPrimary = Color.White,
        secondary = Color(0xFF55606E),
        tertiary = Color(0xFF9A6418),
        background = Color(0xFFF2F2F5),
        onBackground = Color(0xFF16181D),
        surface = Color(0xFFFFFFFF),
        onSurface = Color(0xFF16181D),
        surfaceVariant = Color(0xFFE8E9EE),
        onSurfaceVariant = Color(0xFF4F5661),
        outline = Color(0xFFC9CCD4),
        error = Color(0xFFB3261E),
    )

    val Type = Typography(
        titleLarge = TextStyle(fontWeight = FontWeight.SemiBold, fontSize = 20.sp, lineHeight = 26.sp),
        titleMedium = TextStyle(fontWeight = FontWeight.SemiBold, fontSize = 16.sp, lineHeight = 22.sp),
        bodyMedium = TextStyle(fontSize = 14.sp, lineHeight = 20.sp),
        labelMedium = TextStyle(fontWeight = FontWeight.Medium, fontSize = 12.sp, lineHeight = 16.sp),
        bodySmall = TextStyle(fontFamily = FontFamily.Monospace, fontSize = 12.sp, lineHeight = 16.sp),
    )
}

/**
 * Quiet Studio dark/light. Material You dynamic colour is **opt-in** (Android
 * 12+): the brand palette is the default so escalation amber stays distinct.
 */
@Composable
fun QuietStudioTheme(
    darkTheme: Boolean = isSystemInDarkTheme(),
    dynamicColor: Boolean = false,
    content: @Composable () -> Unit,
) {
    val scheme = when {
        dynamicColor && Build.VERSION.SDK_INT >= Build.VERSION_CODES.S -> {
            val ctx = LocalContext.current
            if (darkTheme) dynamicDarkColorScheme(ctx) else dynamicLightColorScheme(ctx)
        }
        darkTheme -> QuietStudio.Dark
        else -> QuietStudio.Light
    }
    MaterialTheme(colorScheme = scheme, typography = QuietStudio.Type, content = content)
}
