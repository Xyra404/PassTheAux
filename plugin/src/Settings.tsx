import React, { useState } from "react";
import { LunaButtonSetting, LunaSecureTextSetting, LunaSettings, LunaTextSetting } from "@luna/ui";
import { configureBridge, getBridgeConfig } from "./index";

export const Settings = () => {
    const initial = getBridgeConfig();
    const [serverUrl, setServerUrl] = useState(initial.serverUrl ?? "ws://localhost:8787/ws?role=bridge");
    const [bridgeToken, setBridgeToken] = useState(initial.bridgeToken ?? "");
    const [allowInsecure, setAllowInsecure] = useState(Boolean(initial.allowInsecure));

    return (
        <LunaSettings title="PassTheAux Bridge">
            <LunaTextSetting
                title="Server URL"
                desc="WebSocket bridge endpoint (e.g. ws://localhost:8787/ws?role=bridge)"
                value={serverUrl}
                onChange={(e: React.ChangeEvent<HTMLInputElement>) => {
                    setServerUrl(e.target.value);
                }}
            />
            <LunaSecureTextSetting
                title="Bridge Token"
                desc="Exact BRIDGE_TOKEN from passtheaux-server/.env"
                value={bridgeToken}
                onChange={(e: React.ChangeEvent<HTMLInputElement>) => {
                    setBridgeToken(e.target.value);
                }}
            />
            <LunaButtonSetting
                title={`Allow insecure connections: ${allowInsecure ? "On" : "Off"}`}
                desc="Only enable this for a trusted LAN or Tailscale network; the bridge token is sent in plaintext."
                onClick={() => setAllowInsecure(!allowInsecure)}
            />
            <LunaButtonSetting
                title="Save"
                onClick={() => configureBridge({ serverUrl, bridgeToken, allowInsecure })}
            />
        </LunaSettings>
    );
};