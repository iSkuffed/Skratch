// A kept blur, coloured and pulsed, laid over the picture so far as light.
uniform sampler2D u_tex;
uniform float u_side;
uniform vec3 u_color;  // colour times strength
uniform vec2 u_edge;   // glow: where its edge begins and is full; bloom: (-1, -1)
uniform float u_strength;
uniform sampler2D u_mask;    // glow only
uniform sampler2D u_picture; // the picture so far
out vec4 o;

float ign(vec2 p) {
    return fract(52.9829189 * fract(dot(p, vec2(0.06711056, 0.00583715))));
}

void main() {
    vec2 uv = gl_FragCoord.xy / u_side;
    vec3 t = texture(u_tex, uv).rgb;
    vec3 c = texture(u_picture, uv).rgb;
    vec3 light;
    if (u_edge.y < 0.0) {
        // rolls off instead of clipping to white
        light = vec3(1.0) - exp(-t * u_color * u_strength);
    } else {
        light = u_color * u_strength * smoothstep(u_edge.x, u_edge.y, t.r);
        // the light is around the shape; on the shape itself only what is bright picks it up,
        // or a dark one would look painted over
        light *= mix(1.0, 0.12 + 0.88 * max(c.r, max(c.g, c.b)), texture(u_mask, uv).r);
    }
    light = clamp(light, 0.0, 1.0);
    float most = max(light.r, max(light.g, light.b));
    // light can't make white any brighter: there its colour stains the picture instead, or red
    // light on a white cover would not show at all
    float white = min(c.r, min(c.g, c.b));
    vec3 stain = mix(vec3(1.0), light / max(most, 0.0001), most * white);
    vec3 lit = (c + light - c * light) * stain;
    o = vec4(lit + (ign(gl_FragCoord.xy) - 0.5) * step(0.0005, most) / 255.0, 1.0);
}
