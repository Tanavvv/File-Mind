// Gold crystal facets: every facet has its own tint, brightness, fake-metal reflections and twinkle.
uniform float uTime, uIntensity, uContain;
varying vec3 vN; varying vec3 vV; varying float vFace;
void main(){
  vec3 N = normalize(vN), V = normalize(vV);
  if (dot(N, V) < 0.) N = -N;
  float ndv = clamp(dot(N, V), 0., 1.);
  vec3 R = reflect(-V, N);
  float s1 = pow(max(dot(R, normalize(vec3(-.4, .7, .6))), 0.), 18.);
  float s2 = pow(max(dot(R, normalize(vec3(.7, -.3, .6))), 0.), 30.);
  float tw = pow(.5 + .5 * sin(uTime * 1.4 + vFace * 61.), 10.);
  vec3 gold = mix(vec3(.85, .38, .04), vec3(1., .78, .32), fract(vFace * 13.7));
  float lit = .55 + 1.5 * pow(ndv, 1.5) * (.6 + .8 * fract(vFace * 7.3)) + uContain * .25;
  vec3 c = gold * lit + vec3(1., .85, .6) * (s1 * 1.8 + s2 * 1.2) + vec3(1., .92, .75) * tw * (.8 + vFace);
  gl_FragColor = vec4(c * uIntensity, 1.);
}
