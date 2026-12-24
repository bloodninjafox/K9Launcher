# Streaming and jitter updates

These adaptations were made on 2026-12-21 for K9Launcher. The engine's GPL license remains in LICENSE.

* [larp-more-better, 82a3657](https://git.gtahub.st/meercha/larp-more-better/commit/82a3657af3d76bd4daaa305663344a59ff32d8b5) contributed mip recovery and its tests. K9 retains the handle record used by the descriptor registry, its texture copy operations and the existing copy statistics. A failed upgrade retains the last complete texture. Where the data is present, a later complete read can repair missing slices. A partial initial 2D texture can still be shown when no complete copy exists.
* [VODKA, 3377e4e](https://github.com/skuza-oss/vodka/commit/3377e4e91572f6e38be584909726f77911a9541a), adapted upstream from EmanuelErnesto's larp-more-better work, contributed the CPU-readable mip-zero path and tests. K9 carries its own D3D12 footprint size with each part, keeps the existing upload queue, and checks row dimensions before copying the tight rows into the upload allocation. Unsupported layouts take the existing path.
* [Darner, fbfdb5f](https://git.gtahub.st/TrustNo1/Darner/commit/fbfdb5f007b44b33d7f6faa96e6b5fe964856ae4) contributed rounded-up DLSS jitter phases and width tests. Native DLAA remains at eight phases. A 1485-pixel render width going to 2560 now has 24 phases.
