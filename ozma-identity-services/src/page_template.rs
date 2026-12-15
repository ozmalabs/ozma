// SPDX-License-Identifier: AGPL-3.0-only
// Generated from controller/idp.py IdentityProvider.login_page (the f-string, with `{{`/`}}` unescaped).
const HEAD: &str = r##"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="UTF-8">
<meta name="viewport" content="width=device-width, initial-scale=1.0">
<title>Ozma — Sign In</title>
<style>
*, *::before, *::after { box-sizing: border-box; margin: 0; padding: 0; }
body {
    background: #050505;
    color: #f0fdf6;
    font-family: 'Inter', system-ui, sans-serif;
    display: flex; align-items: center; justify-content: center;
    min-height: 100vh;
}
.card {
    background: rgba(20,20,20,0.92);
    border: 1px solid rgba(74,224,164,0.11);
    border-radius: 20px;
    padding: 40px;
    width: 380px;
    max-width: 90vw;
}
.logo {
    font-size: 20px; font-weight: 800; letter-spacing: -0.03em;
    margin-bottom: 32px; text-align: center;
}
.logo span { color: #4ae0a4; }
h2 { font-size: 16px; font-weight: 600; margin-bottom: 20px; text-align: center; }
.error { color: #f26464; font-size: 13px; margin-bottom: 16px; text-align: center; }
form { display: flex; flex-direction: column; gap: 12px; }
input {
    padding: 12px 16px; border-radius: 10px;
    border: 1px solid rgba(74,224,164,0.2);
    background: rgba(255,255,255,0.05);
    color: #f0fdf6; font-size: 14px; font-family: inherit;
    outline: none;
}
input:focus { border-color: #4ae0a4; box-shadow: 0 0 0 3px rgba(74,224,164,0.1); }
button {
    padding: 12px; border-radius: 10px; border: none;
    background: #4ae0a4; color: #050505;
    font-size: 14px; font-weight: 700; font-family: inherit;
    cursor: pointer;
}
button:hover { background: #6ef5bc; }
.divider {
    display: flex; align-items: center; gap: 12px;
    margin: 20px 0; color: rgba(255,255,255,0.3); font-size: 12px;
}
.divider::before, .divider::after {
    content: ""; flex: 1; border-top: 1px solid rgba(255,255,255,0.1);
}
.social-btn {
    display: block; padding: 10px; border-radius: 10px;
    border: 1px solid rgba(255,255,255,0.1);
    color: #f0fdf6; font-size: 13px; font-weight: 600;
    text-decoration: none; text-align: center;
    margin-bottom: 8px;
}
.social-btn:hover { border-color: rgba(74,224,164,0.3); background: rgba(255,255,255,0.03); }
</style>
</head>
<body>
<div class="card">
    <div class="logo">ozma<span>labs</span></div>
    <h2>Sign in to your controller</h2>
    "##;
const MID: &str = r##"
    <form method="POST" action="/auth/login">
        <input type="hidden" name="redirect_to" value=""##;
const MID2: &str = r##"">
        <input type="text" name="username" placeholder="Username" required autocomplete="username">
        <input type="password" name="password" placeholder="Password" required autocomplete="current-password">
        <button type="submit">Sign in</button>
    </form>
    "##;
const TAIL: &str = r##"
</div>
</body>
</html>"##;
