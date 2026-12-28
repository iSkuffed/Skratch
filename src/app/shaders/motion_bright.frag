// What gives off light: for bloom the bright parts of the cover in the mask, for glow the mask.
uniform sampler2D u_tex;
uniform sampler2D u_mask;
uniform float u_side;
uniform float u_threshold; // below 0 for glow
uniform float u_level;     // how bright the brightest of what should bloom is
out vec4 o;
void main() {
    vec2 uv = gl_FragCoord.xy / u_side;
    float m = texture(u_mask, uv).r;
    if (u_threshold < 0.0) {
        o = vec4(vec3(m), 1.0);
        return;
    }
    vec3 c = texture(u_tex, uv).rgb;
    // how bright (`level` in motion_gl.rs is the same): mostly the strongest channel, so neon reds and blues count as light too
    float l = mix(max(c.r, max(c.g, c.b)), dot(c, vec3(0.2126, 0.7152, 0.0722)), 0.4);
    // on a dark cover the threshold sinks until its brightest part gives off all its light
    float dim = min(1.0, u_level / (u_threshold + 0.25));
    o = vec4(c * smoothstep(dim * (u_threshold - 0.06), dim * (u_threshold + 0.25), l) * m, 1.0);
}
