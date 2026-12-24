# Renderer contributions

K9Launcher adapts these upstream changes for its DirectX 12 renderer in the December 24, 2026 release. See [LICENSE](LICENSE) for the engine license.

- Release idle command-list buffer references after retirement. [Mothercore 9b385c7c](https://git.gtahub.st/github/motherforge--mothercore/commit/9b385c7cf505067012888690fbf419d077bda078)
- Order readback copies after GPU writes. [Mothercore 2ed3694e](https://git.gtahub.st/github/motherforge--mothercore/commit/2ed3694e4697ecfc939213c4d1b93c2cca0d7ecd)
- Keep pixel helper lanes progressing in minimum and maximum reductions. [Mothercore 4b6d1435](https://git.gtahub.st/github/motherforge--mothercore/commit/4b6d1435f8ed089d99b5766be290d2b3acc757d2)
- Read eligible final frame uploads from a unique committed mapping. [LARP Even Better eb6 96d33e57](https://git.gtahub.st/larp-even-better/larp-even-better/commit/96d33e57d61248e982df65200cfdc10c100a73b0)
- Prioritize shader discovery and retain compatible shader translations. [Vodka Continued fc639879](https://git.gtahub.st/ClemEsBot1/vodka-continued/commit/fc639879fbbcee160a2c0bb7653923b23c8310d7)
- Prepare four additional object-fade layouts with a bounded queue. [Darner b0bc1ca7](https://git.gtahub.st/TrustNo1/Darner/commit/b0bc1ca741bc81a7e6840d76b155a5acae681f37)
- Trim empty resident pages when available system memory runs low. [Vodka Continued dea345e0](https://git.gtahub.st/ClemEsBot1/vodka-continued/commit/dea345e0e86e19cfa9b91e40ceaf2d13dcb6c828)
- Preserve material noise and improve reflected highlights and temporal lighting. [Vodka reflection fixes 820e31cb](https://git.gtahub.st/LITH/vodka-reflection-fixes/commit/820e31cbcf73ab9f5302098c64b9eec7b81b5521)
