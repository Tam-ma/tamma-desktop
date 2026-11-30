package app.tamma.companion.domain.transport

import java.security.SecureRandom

/**
 * RFC 9562 UUIDv7 generator.
 *
 * `tammad` requires UUIDv7 command IDs (`CommandId::parse`) for idempotent
 * receipt tracking and time-ordered deduplication.
 */
public object UuidV7 {
    private val rng = SecureRandom()

    public fun generate(nowMs: Long = System.currentTimeMillis()): String {
        val rand = ByteArray(10)
        rng.nextBytes(rand)

        val ms = nowMs and 0x0000_FFFF_FFFF_FFFFL
        val msb = (ms shl 16) or
            (0x7L shl 12) or
            (((rand[0].toLong() and 0x0FL) shl 8) or (rand[1].toLong() and 0xFFL))

        val lsb = (0x2L shl 62) or // RFC 4122/9562 variant 10
            (((rand[2].toLong() and 0x3FL) shl 56)) or
            ((rand[3].toLong() and 0xFFL) shl 48) or
            ((rand[4].toLong() and 0xFFL) shl 40) or
            ((rand[5].toLong() and 0xFFL) shl 32) or
            ((rand[6].toLong() and 0xFFL) shl 24) or
            ((rand[7].toLong() and 0xFFL) shl 16) or
            ((rand[8].toLong() and 0xFFL) shl 8) or
            (rand[9].toLong() and 0xFFL)

        val hex = "%016x%016x".format(msb, lsb)
        return buildString(36) {
            append(hex, 0, 8)
            append('-')
            append(hex, 8, 12)
            append('-')
            append(hex, 12, 16)
            append('-')
            append(hex, 16, 20)
            append('-')
            append(hex, 20, 32)
        }
    }
}
