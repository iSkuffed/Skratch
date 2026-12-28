// Bends the picture so far: two waves travelling along `u_dir`, only inside the mask.
uniform sampler2D u_tex;
uniform sampler2D u_mask;
uniform float u_side;
uniform vec2 u_dir;
uniform float u_amount;
uniform float u_length;
uniform vec3 u_phase; // where each wave is, already wrapped to one turn
out vec4 o;
const float TAU = 6.2831853;
void main() {
    vec2 uv = gl_FragCoord.xy / u_side;
    float mask = texture(u_mask, uv).r;
    vec2 across = vec2(-u_dir.y, u_dir.x);
    float a = dot(uv, u_dir) / u_length;
    float b = dot(uv, across) / u_length;
    float w1 = sin(TAU * (a - u_phase.x + 0.3 * sin(TAU * (b * 0.53 + u_phase.y))));
    float w2 = sin(TAU * (a * 1.73 + b * 0.89 - u_phase.z));
    float w3 = sin(TAU * (a * 0.61 - b * 1.31 - u_phase.y + 0.25));
    vec2 off = across * (0.65 * w1 + 0.35 * w2) + u_dir * 0.35 * w3;
    o = vec4(texture(u_tex, uv + off * u_amount * mask).rgb, 1.0);
}
