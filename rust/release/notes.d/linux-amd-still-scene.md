# Linux
- **Smoother when a still scene starts to move.** On Linux with AMD graphics, the first moving picture of an HEVC stream could be many times larger than the others and arrive late, which showed as a brief hitch. The host now has the encoder keep each picture close to its share of the bitrate. A still picture still takes next to no bandwidth.
