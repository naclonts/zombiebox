package game.zombiebox.mobile

import android.content.res.AssetManager
import android.util.Log
import java.nio.ByteBuffer
import java.nio.ByteOrder

/** Shared 22,050 Hz mono PCM samples, with procedural fallbacks for missing assets. */
internal object SampleBank {
    private val files = mapOf(
        RetroSynth.SFX_PISTOL_FIRE to "pistol.wav",
        RetroSynth.SFX_SHOTGUN_FIRE to "shotgun.wav",
        RetroSynth.SFX_ROCKET_LAUNCH to "rocket-launch.wav",
        RetroSynth.SFX_EXPLOSION to "rocket.wav",
        RetroSynth.SFX_MONSTER_ALERT to "zombie-alert.wav",
        RetroSynth.SFX_MONSTER_HIT to "zombie-hurt.wav",
        RetroSynth.SFX_MONSTER_DOWN to "zombie-death.wav",
        RetroSynth.SFX_RIFLE_FIRE to "rifle.wav",
        RetroSynth.SFX_FUEL_PUMP_EXPLOSION to "fuel-pump.wav",
        RetroSynth.SFX_FLAME_STREAM to "flame.wav",
    )

    /**
     * Decode every recorded sample into [bank]. The caller owns the array, so
     * the mixer can keep using the synthesized fallback until this completes.
     */
    fun load(assets: AssetManager, bank: Array<ShortArray>): Array<ShortArray> {
        for ((id, file) in files) {
            try {
                bank[id] = decode(assets.open("audio/$file").use { it.readBytes() })
            } catch (error: Exception) {
                Log.w("ZombieboxAudio", "Could not load $file; using synthesized fallback", error)
            }
        }
        return bank
    }

    private fun decode(bytes: ByteArray): ShortArray {
        val input = ByteBuffer.wrap(bytes).order(ByteOrder.LITTLE_ENDIAN)
        require(bytes.size >= 12 && input.int == 0x46464952) { "Not a RIFF file" }
        input.int // RIFF length
        require(input.int == 0x45564157) { "Not a WAVE file" }
        var formatValid = false
        var dataOffset = -1
        var dataLength = 0
        while (input.remaining() >= 8) {
            val id = input.int
            val length = input.int
            require(length >= 0 && length <= input.remaining()) { "Invalid WAV chunk" }
            val start = input.position()
            if (id == 0x20746d66) {
                require(length >= 16) { "Invalid WAV format" }
                val encoding = input.short.toInt() and 0xffff
                val channels = input.short.toInt() and 0xffff
                val rate = input.int
                input.int // byte rate
                input.short // block alignment
                val bits = input.short.toInt() and 0xffff
                formatValid = encoding == 1 && channels == 1 && rate == RetroSynth.SAMPLE_RATE && bits == 16
            } else if (id == 0x61746164) {
                dataOffset = start
                dataLength = length
            }
            val next = start.toLong() + length + (length and 1)
            require(next <= bytes.size) { "Invalid WAV padding" }
            input.position(next.toInt())
        }
        require(formatValid && dataOffset >= 0 && dataLength > 0 && dataLength % 2 == 0) { "Unsupported WAV format" }
        input.position(dataOffset)
        return ShortArray(dataLength / 2) { input.short }
    }
}
