# Weather artwork

The Live widget uses original Blender Cycles renders. Vela embeds the WebP files in the executable. It draws its own text, controls and SF Symbols over the scene.

The 1356 × 548 backgrounds cover both the reading and the optional forecast. The upper 200 points stay in place when the forecast opens. Leave space near the center for the location, temperature and extremes, and keep the bottom of the sky dark enough for the controls.

Each animation is one transparent WebP with 64 independent full frames. Frames replace the previous image, including transparent pixels. The encoded frame duration is 60 ms. Vela plays clouds and stars at half speed.

| Scene | Background | Animation |
| --- | --- | --- |
| Clear night | `night-clear` | `stars` |
| Clear day | `clear` | `clouds` |
| Partly cloudy, overcast, fog | `fair`, `overcast`, `fog` | `clouds` |
| Drizzle, rain | `rain` | `drizzle`, `showers` |
| Thunderstorm | `storm` | `lightning` |
| Snow | `snow` | `flakes` |

Other night backgrounds also use the `night-` prefix. Run `cargo test --locked ui::sky` to verify base dimensions, animation timing, alpha and movement. For a native preview, see [Previewing the interface](../../README.md#previewing-the-interface).
