// Cubic Bezier wire renderer for the Story Flow Node Graph (Bevy 0.20 WESL).
// Splits cubic into 2 quadratics and evaluates Inigo Quilez's closed-form quadratic SDF
// returning both distance and continuous curve parameter `t`, enabling smooth anti-aliased
// solid and dashed strokes (solid = direct goto, dashed green = conditional branch,
// dashed cyan = story.call).

import bevy_ui_render::ui_vertex_output::UiVertexOutput;

struct ConnectionUniforms {
    p0: vec2<f32>,
    p1: vec2<f32>,
    p2: vec2<f32>,
    p3: vec2<f32>,
    color: vec4<f32>,
    width: f32,
    feather: f32,
    dash_count: f32,
    dash_ratio: f32,
    dash_offset: f32,
    fade_end: f32,
};

@group(1) @binding(0)
var<uniform> u: ConnectionUniforms;

// Returns vec2(signed_distance, closest_t in [0, 1]) to quadratic Bezier (A, B, C).
fn sd_bezier_quadratic(pos: vec2<f32>, A: vec2<f32>, B: vec2<f32>, C: vec2<f32>) -> vec2<f32> {
    let a = B - A;
    let b = A - 2.0 * B + C;
    let c = a * 2.0;
    let d = A - pos;

    let bb = dot(b, b);
    if (bb < 1.0e-6) {
        let ba = C - A;
        let t = clamp(dot(pos - A, ba) / max(dot(ba, ba), 1.0e-6), 0.0, 1.0);
        return vec2<f32>(length((A - pos) + ba * t), t);
    }

    let kk = 1.0 / bb;
    let kx = kk * dot(a, b);
    let ky = kk * (2.0 * dot(a, a) + dot(d, b)) / 3.0;
    let kz = kk * dot(d, a);

    let p = ky - kx * kx;
    let q = kx * (2.0 * kx * kx - 3.0 * ky) + kz;
    let p3 = p * p * p;
    let q2 = q * q;
    let h = q2 + 4.0 * p3;

    var best_d2: f32;
    var best_t: f32;
    if (h >= 0.0) {
        let h_sqrt = sqrt(h);
        let x = (vec2<f32>(h_sqrt, -h_sqrt) - q) * 0.5;
        let uv = sign(x) * pow(abs(x), vec2<f32>(1.0 / 3.0));
        best_t = clamp(uv.x + uv.y - kx, 0.0, 1.0);
        let qpt = d + (c + b * best_t) * best_t;
        best_d2 = dot(qpt, qpt);
    } else {
        let z = sqrt(-p);
        let v = acos(clamp(q / (p * z * 2.0), -1.0, 1.0)) / 3.0;
        let m = cos(v);
        let n = sin(v) * 1.732050808;
        let t3 = clamp(vec3<f32>(m + m, -n - m, n - m) * z - kx, vec3<f32>(0.0), vec3<f32>(1.0));
        let q0 = d + (c + b * t3.x) * t3.x;
        let q1 = d + (c + b * t3.y) * t3.y;
        let q2v = d + (c + b * t3.z) * t3.z;
        let d0 = dot(q0, q0);
        let d1 = dot(q1, q1);
        let d2 = dot(q2v, q2v);
        best_d2 = d0;
        best_t = t3.x;
        if (d1 < best_d2) {
            best_d2 = d1;
            best_t = t3.y;
        }
        if (d2 < best_d2) {
            best_d2 = d2;
            best_t = t3.z;
        }
    }

    return vec2<f32>(sqrt(best_d2), best_t);
}

fn split_cubic(
    p0: vec2<f32>, p1: vec2<f32>, p2: vec2<f32>, p3: vec2<f32>,
) -> array<vec2<f32>, 6> {
    let q0 = mix(p0, p1, 0.5);
    let q1 = mix(p1, p2, 0.5);
    let q2 = mix(p2, p3, 0.5);
    let r0 = mix(q0, q1, 0.5);
    let r1 = mix(q1, q2, 0.5);
    let mid = mix(r0, r1, 0.5);
    return array<vec2<f32>, 6>(
        p0, q0, mid,
        mid, q2, p3,
    );
}

@fragment
fn fragment(in: UiVertexOutput) -> @location(0) vec4<f32> {
    let pos = in.uv * in.size;
    let split = split_cubic(u.p0, u.p1, u.p2, u.p3);
    let r0 = sd_bezier_quadratic(pos, split[0], split[1], split[2]);
    let r1 = sd_bezier_quadratic(pos, split[3], split[4], split[5]);

    var d = r0.x;
    var t_curve = r0.y * 0.5;
    if (r1.x < r0.x) {
        d = r1.x;
        t_curve = 0.5 + r1.y * 0.5;
    }

    let half_width = u.width * 0.5;
    let edge = d - half_width;
    let aa = max(fwidth(edge), u.feather);
    let alpha = 1.0 - smoothstep(-aa, aa, edge);

    // Derivative calls must stay in uniform control flow (before any per-pixel early return).
    let cycle = t_curve * u.dash_count;
    let cycle_fw = clamp(fwidth(cycle), 0.02, 0.25);

    if (alpha <= 0.001 || dot(u.p3 - u.p0, u.p3 - u.p0) < 1.0) {
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }

    var dash_alpha = 1.0;
    var rgb = u.color.rgb;
    if (u.dash_count > 0.0) {
        let phase = fract(cycle - u.dash_offset);
        let half_dash = clamp(u.dash_ratio, 0.1, 0.9) * 0.5;
        let dist_dash = abs(phase - half_dash) - half_dash;
        dash_alpha = 1.0 - smoothstep(-cycle_fw, cycle_fw, dist_dash);
    } else if (u.dash_offset > 0.0) {
        // Subtle traveling highlight pulse along active solid goto wires.
        let pulse_pos = fract(u.dash_offset * 0.35);
        let dp = abs(t_curve - pulse_pos);
        let pulse = exp(-dp * dp * 42.0) * 0.35;
        rgb = rgb + vec3<f32>(pulse, pulse, pulse);
    }

    // Smooth opacity fade to 0.0 at the outer tip for external-script exit rays in Script CFG view.
    let end_fade = mix(1.0, 1.0 - smoothstep(0.08, 1.0, t_curve), u.fade_end);

    return vec4<f32>(rgb, u.color.a * alpha * dash_alpha * end_fade);
}
