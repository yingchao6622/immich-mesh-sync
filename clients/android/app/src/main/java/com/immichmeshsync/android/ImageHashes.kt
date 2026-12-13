package com.immichmeshsync.android

import java.io.DataInputStream
import java.io.EOFException
import java.io.InputStream
import java.security.DigestInputStream
import java.security.MessageDigest

/** Hash raw bytes once. Unsupported or truncated payloads are never used to link assets. */
internal class ImageHashes(source: InputStream) {
    private val raw = MessageDigest.getInstance("SHA-1")
    private val payload = MessageDigest.getInstance("SHA-1")
    private val input = DataInputStream(DigestInputStream(source.buffered(), raw))
    private val buffer = ByteArray(64 * 1024)

    fun read(): Pair<String, String?> {
        val valid = try {
            when (input.readUnsignedShort()) {
                0xffd8 -> jpeg()
                0x8950 -> input.readInt() == 0x4e470d0a && input.readUnsignedShort() == 0x1a0a && png()
                else -> false
            }
        } catch (_: EOFException) {
            false
        }
        while (input.read(buffer) != -1) { /* include trailing data in raw hash */ }
        return raw.hex() to if (valid) payload.hex() else null
    }

    private fun MessageDigest.hex() = digest().joinToString("") { "%02x".format(it) }

    private fun consume(length: Int, include: Boolean) {
        var remaining = length
        while (remaining > 0) {
            val n = minOf(buffer.size, remaining)
            input.readFully(buffer, 0, n)
            if (include) payload.update(buffer, 0, n)
            remaining -= n
        }
    }

    private fun jpeg(): Boolean {
        payload.update("JPEG:".toByteArray())
        while (input.read() == 0xff) {
            var marker = input.readUnsignedByte()
            while (marker == 0xff) marker = input.readUnsignedByte()
            if (marker in 0xd0..0xd7 || marker <= 1) continue
            val include = marker !in 0xe0..0xef && marker != 0xfe
            if (include) {
                payload.update(0xff.toByte())
                payload.update(marker.toByte())
            }
            if (marker == 0xd9) return input.read() == -1
            if (marker == 0xda) {
                // Trailing data may be a Motion Photo companion. Refuse a still-only match.
                var last = 0
                while (true) {
                    val n = input.read(buffer)
                    if (n < 0) return last == 0xffd9
                    payload.update(buffer, 0, n)
                    for (i in maxOf(0, n - 2) until n) {
                        last = ((last and 255) shl 8) or (buffer[i].toInt() and 255)
                    }
                }
            }
            val length = input.readUnsignedShort()
            if (length < 2) return false
            if (include) {
                payload.update((length ushr 8).toByte())
                payload.update(length.toByte())
            }
            consume(length - 2, include)
        }
        return false
    }

    private fun png(): Boolean {
        payload.update("PNG:".toByteArray())
        val skip = setOf("eXIf", "tEXt", "iTXt", "zTXt", "tIME", "pHYs")
        val typeBytes = ByteArray(4)
        var header = false
        while (true) {
            val length = input.readInt()
            if (length < 0) return false
            input.readFully(typeBytes)
            val type = String(typeBytes, Charsets.US_ASCII)
            if (type == "IHDR") header = true
            if (type !in skip) payload.update(typeBytes)
            consume(length, type !in skip)
            input.readInt() // CRC
            if (type == "IEND") return header && input.read() == -1
        }
    }
}
