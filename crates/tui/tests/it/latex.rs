use pixy_tui::latex::{RenderLatexOptions, render_latex};

fn check(source: &str, display: bool, expected: Option<&str>) {
    assert_eq!(
        render_latex(source, RenderLatexOptions { display }).as_deref(),
        expected,
        "{source:?}"
    );
}

#[test]
fn jacobian_conjecture_session_using_dollar_delimiters() {
    check(
        r#"\mathbb{C}^3 \to \mathbb{C}^3"#,
        false,
        Some(r#"ℂ³ → ℂ³"#),
    );
    check(
        r#"\{3x+2y,\; 27x^2-4z-1,\; x(x-1)(x+1)\} \quad\Rightarrow\quad x \in \{0, \pm 1\},"#,
        false,
        Some(r#"{3x+2y, 27x²-4z-1, x(x-1)(x+1)} ⇒ x ∈ {0, ± 1},"#),
    );
    check(
        r#"F_1 = -\frac{1}{4x^2}."#,
        false,
        Some(r#"F₁ = -1/(4x²)."#),
    );
    check(r#"-2"#, false, Some(r#"-2"#));
    check(r#"(0,0,-1/4)"#, false, Some(r#"(0,0,-1/4)"#));
    check(r#"(1,-3/2,13/2)"#, false, Some(r#"(1,-3/2,13/2)"#));
    check(r#"(1,1,1)"#, false, Some(r#"(1,1,1)"#));
    check(r#"(2,1,0)"#, false, Some(r#"(2,1,0)"#));
    check(r#"(-1/4, 0, 0)"#, false, Some(r#"(-1/4, 0, 0)"#));
    check(
        r#"\{(0,0,-1/4), (1,-3/2,13/2), (-1,3/2,13/2)\}"#,
        false,
        Some(r#"{(0,0,-1/4), (1,-3/2,13/2), (-1,3/2,13/2)}"#),
    );
    check(r#"(2,1,1)"#, false, Some(r#"(2,1,1)"#));
    check(r#"(7/3,-2/5,11/7)"#, false, Some(r#"(7/3,-2/5,11/7)"#));
    check(
        r#"\{y - p(x),\; q(x)\}"#,
        false,
        Some(r#"{y - p(x), q(x)}"#),
    );
    check(r#"\deg q = 3"#, false, Some(r#"deg q = 3"#));
    check(
        r#"[\mathbb{C}(x,y,z):\mathbb{C}(F_1,F_2,F_3)] = 3"#,
        false,
        Some(r#"[ℂ(x,y,z):ℂ(F₁,F₂,F₃)] = 3"#),
    );
    check(r#"u = 1+xy"#, false, Some(r#"u = 1+xy"#));
    check(
        r#"G = u^2 z + y^2(4+3xy)"#,
        false,
        Some(r#"G = u² z + y²(4+3xy)"#),
    );
    check(r#"F_1 = uG"#, false, Some(r#"F₁ = uG"#));
    check(r#"F_2 = y + 3xG"#, false, Some(r#"F₂ = y + 3xG"#));
    check(r#"x=0"#, false, Some(r#"x = 0"#));
    check(r#"F_2 = F_3 = 0"#, false, Some(r#"F₂ = F₃ = 0"#));
    check(r#"xy = -3/2"#, false, Some(r#"xy = -3/2"#));
    check(r#"x^2 z = 13/2"#, false, Some(r#"x² z = 13/2"#));
    check(r#"\mathbb{C}^*"#, false, Some(r#"ℂ^*"#));
    check(
        r#"s \mapsto (s,\, -\tfrac{3}{2s},\, \tfrac{13}{2s^2})"#,
        false,
        Some(r#"s ↦ (s, -3/(2s), 13/(2s²))"#),
    );
    check(r#"X"#, false, Some(r#"X"#));
    check(r#"p_\pm"#, false, Some(r#"p_±"#));
    check(
        r#"F(-x,-y,z) = (F_1, -F_2, -F_3)"#,
        false,
        Some(r#"F(-x,-y,z) = (F₁, -F₂, -F₃)"#),
    );
    check(r#"p_0"#, false, Some(r#"p₀"#));
    check(r#"s \to \infty"#, false, Some(r#"s → ∞"#));
    check(r#"(0,0,0)"#, false, Some(r#"(0,0,0)"#));
    check(r#"\Rightarrow"#, false, Some(r#"⇒"#));
    check(r#"\ge 2"#, false, Some(r#"≥ 2"#));
    check(r#"\ge 3"#, false, Some(r#"≥ 3"#));
    check(r#"1"#, false, Some(r#"1"#));
    check(
        r#"\mathrm{diag}(-1/2,1,1),\quad F_{\rm intrinsic}(\lambda)"#,
        false,
        Some(r#"diag(-1/2,1,1), F_intrinsic(λ)"#),
    );
    check(r#"4+3xy"#, false, Some(r#"4+3xy"#));
}

#[test]
fn satellite_calculation_session_using_bracket_delimiters() {
    check(
        r#"E \approx \frac{0.1\ \text{lux}}{100\ \text{lm/W}} = 0.001\ \text{W/m}^2"#,
        false,
        Some(r#"E ≈ (0.1 lux)/(100 lm/W) = 0.001 W/m²"#),
    );
    check(
        r#"\boxed{1\ \text{milliwatt per square metre}}"#,
        false,
        Some(r#"[1 milliwatt per square metre]"#),
    );
    check(
        r#"5\ \text{km}^2 = 5{,}000{,}000\ \text{m}^2"#,
        false,
        Some(r#"5 km² = 5,000,000 m²"#),
    );
    check(
        r#"P_{\text{light}} = 0.001 \times 5{,}000{,}000
= \boxed{5{,}000\ \text{W}}"#,
        false,
        Some(r#"P_light = 0.001 × 5,000,000 = [5,000 W]"#),
    );
    check(
        r#"P_{\text{electric}} = 5\ \text{kW} \times 0.2
= \boxed{1\ \text{kW}}"#,
        false,
        Some(r#"P_electric = 5 kW × 0.2 = [1 kW]"#),
    );
    check(
        r#"\pi(2.5\ \text{km})^2 = 19.6\ \text{km}^2"#,
        false,
        Some(r#"π(2.5 km)² = 19.6 km²"#),
    );
    check(
        r#"0.001\ \text{W/m}^2 \times 19.6 \times 10^6\ \text{m}^2
\approx \boxed{20\ \text{kW optical}}"#,
        false,
        Some(r#"0.001 W/m² × 19.6 × 10⁶ m² ≈ [20 kW optical]"#),
    );
    check(
        r#"1\ \text{kW} \times \frac{1}{3600}\ \text{hour}
= \boxed{0.28\ \text{Wh}}"#,
        false,
        Some(r#"1 kW × 1/3600 hour = [0.28 Wh]"#),
    );
}

#[test]
fn jacobian_conjecture_sessions_using_parenthesis_and_bracket_delimiters() {
    check(
        r#"\det\!\left(\frac{\partial(F_1,F_2,F_3)}{\partial(x,y,z)}\right)=-2."#,
        false,
        Some(r#"det((∂(F₁,F₂,F₃))/(∂(x,y,z))) = -2."#),
    );
    check(
        r#"\begin{aligned}
F(0,0,-\tfrac14)&=(-\tfrac14,0,0),\\
F(1,-\tfrac32,\tfrac{13}2)&=(-\tfrac14,0,0),\\
F(-1,\tfrac32,\tfrac{13}2)&=(-\tfrac14,0,0).
\end{aligned}"#,
        false,
        Some(
            r#"F(0,0,-1/4) = (-1/4,0,0),
F(1,-3/2,13/2) = (-1/4,0,0),
F(-1,3/2,13/2) = (-1/4,0,0)."#,
        ),
    );
    check(r#"F=(F_1,F_2,F_3)"#, false, Some(r#"F = (F₁,F₂,F₃)"#));
    check(r#"F"#, false, Some(r#"F"#));
    check(r#"3"#, false, Some(r#"3"#));
}

#[test]
fn jacobian_matrix_session_using_dollar_delimiters() {
    check(
        r#"J = \begin{pmatrix}
\frac{\partial f_1}{\partial x} & \frac{\partial f_1}{\partial y} & \frac{\partial f_1}{\partial z} \\
\frac{\partial f_2}{\partial x} & \frac{\partial f_2}{\partial y} & \frac{\partial f_2}{\partial z} \\
\frac{\partial f_3}{\partial x} & \frac{\partial f_3}{\partial y} & \frac{\partial f_3}{\partial z}
\end{pmatrix}"#,
        false,
        Some(
            r#"J = ⎛ (∂ f₁)/(∂ x) │ (∂ f₁)/(∂ y) │ (∂ f₁)/(∂ z) ⎞
    ⎜ (∂ f₂)/(∂ x) │ (∂ f₂)/(∂ y) │ (∂ f₂)/(∂ z) ⎟
    ⎝ (∂ f₃)/(∂ x) │ (∂ f₃)/(∂ y) │ (∂ f₃)/(∂ z) ⎠"#,
        ),
    );
    check(
        r#"\begin{aligned}
f_1 &= (1+xy)^3 z + y^2(1+xy)(4+3xy) \\
f_2 &= y + 3x(1+xy)^2 z + 3xy^2(4+3xy) \\
f_3 &= 2x - 3x^2y - x^3z
\end{aligned}"#,
        false,
        Some(
            r#"f₁ = (1+xy)³ z + y²(1+xy)(4+3xy)
f₂ = y + 3x(1+xy)² z + 3xy²(4+3xy)
f₃ = 2x - 3x²y - x³z"#,
        ),
    );
    check(r#"x, y, z"#, false, Some(r#"x, y, z"#));
    check(r#"(x, y, z)"#, false, Some(r#"(x, y, z)"#));
    check(r#"(0,\; 0,\; -\tfrac14)"#, false, Some(r#"(0, 0, -1/4)"#));
    check(r#"(-\tfrac14,\; 0,\; 0)"#, false, Some(r#"(-1/4, 0, 0)"#));
    check(
        r#"(1,\; -\tfrac32,\; \tfrac{13}{2})"#,
        false,
        Some(r#"(1, -3/2, 13/2)"#),
    );
    check(
        r#"(-1,\; \tfrac32,\; \tfrac{13}{2})"#,
        false,
        Some(r#"(-1, 3/2, 13/2)"#),
    );
    check(r#"(-\frac14, 0, 0)"#, false, Some(r#"(-1/4, 0, 0)"#));
    check(
        r#"F: \mathbb{C}^3 \to \mathbb{C}^3"#,
        false,
        Some(r#"F: ℂ³ → ℂ³"#),
    );
    check(
        r#"F(0,0,-\tfrac14) = F(1,-\tfrac32,\tfrac{13}{2}) = F(-1,\tfrac32,\tfrac{13}{2}) = (-\tfrac14, 0, 0)"#,
        false,
        Some(r#"F(0,0,-1/4) = F(1,-3/2,13/2) = F(-1,3/2,13/2) = (-1/4, 0, 0)"#),
    );
    check(r#"\mathbb{C}^3"#, false, Some(r#"ℂ³"#));
    check(
        r#"\begin{aligned}
f_1 &= \frac{f_1^{\text{ut}}(u,t)}{x^2}, \quad
f_2 = \frac{f_2^{\text{ut}}(u,t)}{x}, \quad
f_3 = x\,(2 - 3u - t)
\end{aligned}"#,
        false,
        Some(r#"f₁ = (f₁ᵘᵗ(u,t))/(x²), f₂ = (f₂ᵘᵗ(u,t))/x, f₃ = x (2 - 3u - t)"#),
    );
    check(r#"\det J_F"#, false, Some(r#"det J_F"#));
    check(r#"(-\tfrac14, 0, 0)"#, false, Some(r#"(-1/4, 0, 0)"#));
    check(r#"u = xy"#, false, Some(r#"u = xy"#));
    check(r#"t = x^2z"#, false, Some(r#"t = x²z"#));
    check(r#"x \neq 0"#, false, Some(r#"x ≠ 0"#));
    check(
        r#"f_1^{\text{ut}}, f_2^{\text{ut}}"#,
        false,
        Some(r#"f₁ᵘᵗ, f₂ᵘᵗ"#),
    );
    check(r#"u,t"#, false, Some(r#"u,t"#));
    check(r#"x"#, false, Some(r#"x"#));
    check(r#"x, x^2"#, false, Some(r#"x, x²"#));
    check(
        r#"\mathbb{C}^n \to \mathbb{C}^n"#,
        false,
        Some(r#"ℂⁿ → ℂⁿ"#),
    );
    check(r#"n \geq 2"#, false, Some(r#"n ≥ 2"#));
    check(r#"\mathbb{P}^3"#, false, Some(r#"ℙ³"#));
}

#[test]
fn extended_formulas_from_a_renderer_stress_test_session() {
    check(r#"e^{i\pi}+1=0"#, false, Some(r#"e^(iπ)+1 = 0"#));
    check(
        r#"\boxed{
\mathcal{Z}(\beta)
=
\int_{\mathcal M}
\exp\!\left(
-\beta\left[
\frac12 g^{ij}(x)\,\partial_i\phi\,\partial_j\phi
+V(\phi)
\right]\right)
\mathcal D\phi
}"#,
        false,
        Some(r#"[Z(β) = ∫_M exp( -β[ 1/2 gⁱʲ(x) ∂ᵢϕ ∂ⱼϕ +V(ϕ) ]) Dϕ]"#),
    );
    check(
        r#"\begin{aligned}
\nabla_\mu T^{\mu\nu}
&=
\frac{1}{\sqrt{-g}}
\partial_\mu\!\left(\sqrt{-g}\,T^{\mu\nu}\right)
+\Gamma^\nu_{\mu\lambda}T^{\mu\lambda}
=0, \\[4pt]
R_{\mu\nu}-\frac12 Rg_{\mu\nu}+\Lambda g_{\mu\nu}
&=
\frac{8\pi G}{c^4}T_{\mu\nu}.
\end{aligned}"#,
        false,
        Some(
            r#"∇_μ T^(μν) = 1/(√(-g)) ∂_μ(√(-g) T^(μν)) +Γ^ν_(μλ)T^(μλ) = 0,
R_(μν)-1/2 Rg_(μν)+Λ g_(μν) = (8π G)/(c⁴)T_(μν)."#,
        ),
    );
    check(
        r#"f(z)
=
\frac{1}{2\pi i}
\oint_{\gamma}
\frac{f(\zeta)}{\zeta-z}\,d\zeta,
\qquad
\det\!\begin{pmatrix}
\lambda-a & -b & 0\\
-c & \lambda-d & -e\\
0 & -f & \lambda-g
\end{pmatrix}
=0."#,
        false,
        Some(
            r#"f(z) = 1/(2π i) ∮_γ (f(ζ))/(ζ-z) dζ, det⎛ λ-a │ -b  │ 0   ⎞ = 0.
                                        ⎜ -c  │ λ-d │ -e  ⎟
                                        ⎝ 0   │ -f  │ λ-g ⎠"#,
        ),
    );
    check(
        r#"\Psi(x,t)=
\sum_{n=1}^{\infty}
\underbrace{
c_n
\sqrt{\frac{2}{L}}
\sin\!\left(\frac{n\pi x}{L}\right)
}_{\text{spatial eigenmode}}
\exp\!\left(-\frac{i\hbar n^2\pi^2}{2mL^2}t\right),
\qquad
|\Psi(x,t)|^2
=
\begin{cases}
\Psi^\ast\Psi, & 0<x<L,\\
0, & \text{otherwise}.
\end{cases}"#,
        false,
        Some(
            r#"                                                                                                 ⎧ Ψ^∗Ψ if 0 < x < L,
Ψ(x,t) = ∑ₙ₌₁^∞ cₙ √(2/L) sin((nπ x)/L)_(spatial eigenmode) exp(-(iℏ n²π²)/(2mL²)t), |Ψ(x,t)|² = ⎨
                                                                                                 ⎩ 0    otherwise."#,
        ),
    );
    check(
        r#"x=\frac{-b\pm\sqrt{b^2-4ac}}{2a}"#,
        false,
        Some(r#"x = (-b±√(b²-4ac))/(2a)"#),
    );
    check(
        r#"\int_0^\infty e^{-x^2}\,dx=\frac{\sqrt{\pi}}{2}"#,
        false,
        Some(r#"∫₀^∞ e^(-x²) dx = (√π)/2"#),
    );
    check(
        r#"e^{i\theta}=\cos\theta+i\sin\theta"#,
        false,
        Some(r#"e^(iθ) = cos θ+i sin θ"#),
    );
    check(
        r#"\sum_{n=1}^{\infty}\frac{1}{n^2}=\frac{\pi^2}{6}"#,
        false,
        Some(r#"∑ₙ₌₁^∞1/(n²) = π²/6"#),
    );
    check(
        r#"\lim_{x\to 0}\frac{\sin x}{x}=1"#,
        false,
        Some(r#"lim[x→0] (sin x)/x = 1"#),
    );
    check(
        r#"\lim_{n\to\infty}
\left(1+\frac{1}{n}\right)^n=e"#,
        false,
        Some(r#"lim[n→∞] (1+1/n)ⁿ = e"#),
    );
    check(
        r#"\int_0^1 \frac{x^2}{1+x^3}\,dx
=\frac{1}{3}\ln 2"#,
        false,
        Some(r#"∫₀¹ x²/(1+x³) dx = 1/3 ln 2"#),
    );
    check(
        r#"\sum_{k=1}^{n}\frac{k}{k+1}
=n+1-H_{n+1}"#,
        false,
        Some(r#"∑ₖ₌₁ⁿk/(k+1) = n+1-Hₙ₊₁"#),
    );
    check(
        r#"\frac{
  \displaystyle \frac{x^2+1}{x-1}
  -
  \displaystyle \frac{2x}{x+1}
}{
  \displaystyle \frac{x}{x^2-1}
}"#,
        false,
        Some(r#"((x²+1)/(x-1) - 2x/(x+1))/(x/(x²-1))"#),
    );
    check(
        r#"\lim_{x\to 0}
\frac{
  \displaystyle \frac{\sin x}{x}-1
}{
  \displaystyle \frac{e^x-1}{x}-1
}
=0"#,
        false,
        Some(r#"lim[x→0] ((sin x)/x-1)/((eˣ-1)/x-1) = 0"#),
    );
    check(
        r#"\frac{
  1+\displaystyle\frac{1}{1+\frac{1}{x}}
}{
  1-\displaystyle\frac{1}{1-\frac{1}{x}}
}"#,
        false,
        Some(r#"(1+1/(1+1/x))/(1-1/(1-1/x))"#),
    );
    check(
        r#"\sum_{n=1}^{\infty}
\frac{
  \displaystyle \frac{1}{n}-\frac{1}{n+1}
}{
  \displaystyle 1+\frac{1}{n^2}
}"#,
        false,
        Some(r#"∑ₙ₌₁^∞ (1/n-1/(n+1))/(1+1/(n²))"#),
    );
}

#[test]
fn renders_common_symbols_roots_sums_and_integrals() {
    check(
        r#"\sum_{i=0}^n \alpha_i + \int_0^\infty e^{-x^2}\,dx = \sqrt{\pi}"#,
        false,
        Some(r#"∑ᵢ₌₀ⁿ αᵢ + ∫₀^∞ e^(-x²) dx = √π"#),
    );
}

#[test]
fn renders_common_accents_and_binomial_notation() {
    check(
        r#"\binom{n}{k}+\vec{x}+\hat{y}+\overline{AB}"#,
        false,
        Some(r#"(n choose k)+x⃗+ŷ+overline(AB)"#),
    );
}

#[test]
fn renders_extended_symbols_and_negated_relations() {
    check(
        r#"\epsilon+\varepsilon+\varsigma+\varkappa+\oplus+\otimes+\therefore+\because"#,
        false,
        Some(r#"ϵ+ε+ς+ϰ+⊕+⊗+∴+∵"#),
    );
    check(
        r#"A\not\subseteq B,\quad x\not\in X"#,
        false,
        Some(r#"A ⊈ B, x ∉ X"#),
    );
}

#[test]
fn renders_relational_algebra_join_operators() {
    check(
        r#"R\bowtie S,\quad R\Join S"#,
        false,
        Some(r#"R ⋈ S, R ⋈ S"#),
    );
    check(
        r#"R\ltimes S,\quad R\rtimes S"#,
        false,
        Some(r#"R ⋉ S, R ⋊ S"#),
    );
    check(
        r#"R\leftouterjoin S,\quad R\rightouterjoin S,\quad R\fullouterjoin S"#,
        false,
        Some(r#"R ⟕ S, R ⟖ S, R ⟗ S"#),
    );
}

#[test]
fn renders_delimiter_commands_and_invisible_delimiters() {
    check(
        r#"\lvert{x}\rvert+\lVert{v}\rVert+\left.\frac{dy}{dx}\right|_{x=0}"#,
        false,
        Some(r#"|x|+‖v‖+dy/(dx)|ₓ₌₀"#),
    );
    check(
        r#"\left\lbrace x \middle| x>0 \right\rbrace"#,
        false,
        Some(r#"{ x | x > 0 }"#),
    );
}

#[test]
fn renders_named_modular_overlaid_and_underlaid_operators() {
    check(
        r#"\operatorname*{arg\,max}_{x\in X} f(x)"#,
        false,
        Some(r#"arg max[x∈X] f(x)"#),
    );
    check(
        r#"a\bmod n,\quad a\equiv b\pmod n"#,
        false,
        Some(r#"a mod n, a ≡ b (mod n)"#),
    );
    check(
        r#"\overset{!}{=}+\underset{n}{x}+\stackrel{def}{=}"#,
        false,
        Some(r#"=^!+xₙ+=ᵈᵉᶠ"#),
    );
}

#[test]
fn renders_indexed_roots_and_additional_accents_and_wrappers() {
    check(
        r#"\sqrt[2]{x}+\sqrt[3]{x}+\sqrt[4]{x}+\sqrt[n]{x}+\sqrt[k]{x+1}"#,
        false,
        Some(r#"√x+∛x+∜x+ⁿ√x+ᵏ√(x+1)"#),
    );
    check(
        r#"\acute{x}+\grave{y}+\widehat{xyz}+\overrightarrow{AB}"#,
        false,
        Some(r#"x́+ỳ+widehat(xyz)+overrightarrow(AB)"#),
    );
    check(
        r#"\textnormal{hello}+\mbox{world}+\boldsymbol{x}+{\rm roman}+{\bf bold}+{\it italic}+{\sf sans}+{\tt mono}+{\cal calligraphic}+{\sl slanted}"#,
        false,
        Some(r#"hello+world+x+roman+bold+italic+sans+mono+calligraphic+slanted"#),
    );
}

#[test]
fn renders_additional_display_environments() {
    check(
        r#"\begin{equation}\begin{split}a&=b\\&=c\end{split}\end{equation}"#,
        false,
        Some(
            r#"a = b
= c"#,
        ),
    );
    check(
        r#"\begin{alignedat}{2}a&=b&\quad c&=d\\e&=f&g&=h\end{alignedat}"#,
        false,
        Some(
            r#"a = b c = d
e = f g = h"#,
        ),
    );
}

#[test]
fn uses_natural_case_conditions_and_aligns_matrix_columns() {
    check(
        r#"f(x)=\begin{cases}a & x<0 \\ b & \text{if }x=0 \\ c & \text{otherwise}\end{cases}"#,
        false,
        Some(
            r#"       ⎧ a if x < 0
f(x) = ⎨ b if x = 0
       ⎩ c otherwise"#,
        ),
    );
    check(
        r#"\begin{pmatrix}1&200\\3000&4\end{pmatrix}"#,
        false,
        Some(
            r#"⎛ 1    │ 200 ⎞
⎝ 3000 │ 4   ⎠"#,
        ),
    );
}

#[test]
fn composes_matrices_with_fractions_and_adjacent_matrices() {
    check(
        r#"R\left(\frac{\pi}{4}\right)
=
\begin{pmatrix}
\frac{\sqrt{2}}{2} & -\frac{\sqrt{2}}{2}\\
\frac{\sqrt{2}}{2} & \frac{\sqrt{2}}{2}
\end{pmatrix}."#,
        true,
        Some(
            r#"   π
R( ─ ) = ⎛ (√2)/2 │ -(√2)/2 ⎞
   4     ⎝ (√2)/2 │ (√2)/2  ⎠."#,
        ),
    );
    check(
        r#"\mathbf w
=
R\left(\frac{\pi}{4}\right)
\begin{pmatrix}1\\0\end{pmatrix}
=
\begin{pmatrix}\frac{\sqrt{2}}{2}\\\frac{\sqrt{2}}{2}\end{pmatrix}."#,
        true,
        Some(
            r#"       π
w = R( ─ ) ⎛ 1 ⎞ = ⎛ (√2)/2 ⎞
       4   ⎝ 0 ⎠   ⎝ (√2)/2 ⎠."#,
        ),
    );
    check(
        r#"A\mathbf e_1=\begin{pmatrix}\pi\\0\end{pmatrix},\qquad A\mathbf e_2=\begin{pmatrix}0\\\frac{1}{\pi}\end{pmatrix}."#,
        true,
        Some(
            r#"Ae₁ = ⎛ π ⎞, Ae₂ = ⎛ 0   ⎞
      ⎝ 0 ⎠        ⎝ 1/π ⎠."#,
        ),
    );
    check(
        r#"\sum_{i=0}^n x_i=\begin{pmatrix}a&b\\c&d\end{pmatrix}."#,
        true,
        Some(
            r#" n
 ∑  xᵢ = ⎛ a │ b ⎞
i=0      ⎝ c │ d ⎠."#,
        ),
    );
}

#[test]
fn normalizes_relation_multiplication_and_named_operator_spacing() {
    check(r#"x=y"#, false, Some(r#"x = y"#));
    check(r#"x =y"#, false, Some(r#"x = y"#));
    check(
        r#"x=
y"#,
        false,
        Some(r#"x = y"#),
    );
    check(
        r#"x
=
y"#,
        false,
        Some(r#"x = y"#),
    );
    check(r#"x_{i=0}"#, false, Some(r#"xᵢ₌₀"#));
    check(r#"x\neq0"#, false, Some(r#"x ≠ 0"#));
    check(r#"A\to B"#, false, Some(r#"A → B"#));
    check(r#"\pi\cdot\frac{1}{\pi}"#, false, Some(r#"π · 1/π"#));
    check(r#"\sin\theta"#, false, Some(r#"sin θ"#));
    check(r#"\sin^2 x"#, false, Some(r#"sin² x"#));
    check(r#"-\sin\theta"#, false, Some(r#"-sin θ"#));
    check(r#"i\sin\theta"#, false, Some(r#"i sin θ"#));
    check(r#"\det(A)"#, false, Some(r#"det(A)"#));
}

#[test]
fn treats_a_backslash_followed_by_a_line_ending_as_control_space() {
    check(
        r#"\boxed{
(1,1,1),\ (1,1,2),\ (1,2,5),\ (1,5,13),\ (2,5,29),\
(1,13,34),\ (1,34,89)
}."#,
        true,
        Some(r#"[(1,1,1), (1,1,2), (1,2,5), (1,5,13), (2,5,29), (1,13,34), (1,34,89)]."#),
    );
    check("a\\\r\nb", false, Some(r#"a b"#));
}

#[test]
fn stacks_operator_limits_in_display_mode() {
    check(
        r#"\sum_{i=0}^n x_i"#,
        true,
        Some(
            r#" n
 ∑  xᵢ
i=0"#,
        ),
    );
    check(
        r#"\min_{x\in X} f(x)"#,
        true,
        Some(
            r#"min f(x)
x∈X"#,
        ),
    );
    check(
        r#"\operatorname*{arg\,max}_{x\in X} f(x)"#,
        true,
        Some(
            r#"arg max f(x)
  x∈X"#,
        ),
    );
    check(
        r#"\int\nolimits_0^1 f(x)\,dx"#,
        true,
        Some(r#"∫₀¹ f(x) dx"#),
    );
    check(
        r#"\int\limits_0^1 f(x)\,dx"#,
        true,
        Some(
            r#"1
∫ f(x) dx
0"#,
        ),
    );
}

#[test]
fn centers_even_case_rows_around_a_middle_brace() {
    check(
        r#"f(x) = \begin{cases} x^{2} & x \geq 0 \\ -x & x < 0 \end{cases}"#,
        false,
        Some(
            r#"       ⎧ x² if x ≥ 0
f(x) = ⎨
       ⎩ -x if x < 0"#,
        ),
    );
}

#[test]
fn stacks_fractions_in_display_mode() {
    check(
        r#"x=\frac{-b\pm\sqrt{b^2-4ac}}{2a}"#,
        true,
        Some(
            r#"    -b±√(b²-4ac)
x = ────────────
         2a"#,
        ),
    );
    check(
        r#"\frac{x^2+1}{x-1}"#,
        true,
        Some(
            r#"x²+1
────
x-1"#,
        ),
    );
    check(
        r#"\frac{1}
{2}"#,
        true,
        Some(
            r#"1
─
2"#,
        ),
    );
}

#[test]
fn keeps_nested_display_fractions_linear() {
    check(
        r#"\frac{\frac{x^2+1}{x-1}-\frac{2x}{x+1}}{\frac{x}{x^2-1}}"#,
        true,
        Some(
            r#"(x²+1)/(x-1)-2x/(x+1)
─────────────────────
      x/(x²-1)"#,
        ),
    );
    check(
        r#"\lim_{x\to 0}\frac{\frac{\sin x}{x}-1}{\frac{e^x-1}{x}-1}=0"#,
        true,
        Some(
            r#"     (sin x)/x-1
lim  ─────────── = 0
x→0  (eˣ-1)/x-1"#,
        ),
    );
    check(
        r#"\frac{1+\frac{1}{1+\frac{1}{x}}}{1-\frac{1}{1-\frac{1}{x}}}"#,
        true,
        Some(
            r#"1+1/(1+1/x)
───────────
1-1/(1-1/x)"#,
        ),
    );
}

#[test]
fn lays_out_unsupported_and_nested_scripts_while_keeping_script_fractions_linear() {
    check(
        r#"\partial_tU_2(t,0)=Aj_*(1-t)^{-A-1}.\qquad x^{n^2}+x_{i_j}"#,
        true,
        Some(
            r#"                            2
                    -A-1   n
∂ₜU₂(t,0) = Aj (1-t)    . x  +x
              *                i
                                j"#,
        ),
    );
    check(
        r#"e^{\frac{1}{2}}+\tfrac{1}{2}"#,
        true,
        Some(r#"e^(1/2)+1/2"#),
    );
}

#[test]
fn returns_undefined_for_unsupported_commands() {
    check(r#"x + \unknown{y}"#, false, None);
}

#[test]
fn returns_undefined_for_malformed_groups_and_environments() {
    check(r#"\frac{1}{x"#, false, None);
    check(r#"x}"#, false, None);
    check(r#"\begin{matrix}1 & 2"#, false, None);
    check(r#"x\"#, false, None);
}
