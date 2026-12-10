// Molten core: domain-warped fbm gives organic convection; thin "veins" give hot filaments.
uniform float uTime, uIntensity, uContain;
varying vec3 vP; varying vec3 vN; varying vec3 vV;
float h(vec3 p){ p = fract(p*0.3183099 + .1); p *= 17.; return fract(p.x*p.y*p.z*(p.x+p.y+p.z)); }
float n(vec3 x){
  vec3 i = floor(x), f = fract(x); f = f*f*(3.-2.*f);
  return mix(mix(mix(h(i),h(i+vec3(1,0,0)),f.x), mix(h(i+vec3(0,1,0)),h(i+vec3(1,1,0)),f.x), f.y),
             mix(mix(h(i+vec3(0,0,1)),h(i+vec3(1,0,1)),f.x), mix(h(i+vec3(0,1,1)),h(i+vec3(1,1,1)),f.x), f.y), f.z);
}
float fbm(vec3 p){ float a=.5, s=0.; for(int i=0;i<4;i++){ s+=a*n(p); p=p*2.03+7.1; a*=.5; } return s; }
void main(){
  vec3 p = vP * 2.4; float t = uTime * .22;
  vec3 q = vec3(fbm(p+t), fbm(p+5.2-t), fbm(p+t*.7+9.));
  float f = fbm(p + 1.9*q + vec3(0., t, 0.));
  float veins = pow(1. - abs(2.*fbm(p*1.7 + q*2.2) - 1.), 3.);
  float heat = clamp(f*1.35 + veins*.65, 0., 1.5);
  float facing = abs(dot(normalize(vN), normalize(vV)));          // 1 at centre of disc
  heat += (facing - .5) * .45 + uContain * .12;                    // hotter, whiter centre
  vec3 deep = vec3(.50,.10,.01), amber = vec3(1.,.40,.04), gold = vec3(1.,.72,.20), hot = vec3(1.,.94,.78);
  vec3 c = mix(deep, amber, smoothstep(.15,.55,heat));
  c = mix(c, gold, smoothstep(.5,.9,heat));
  c = mix(c, hot, smoothstep(.95,1.35,heat) + veins*.18*facing);
  gl_FragColor = vec4(c * (0.9 + heat*2.2) * uIntensity, 1.);      // >1 on purpose: only the hottest parts bloom
}
