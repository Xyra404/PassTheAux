import React, { useState } from "react";
import { LunaSecureTextSetting, LunaSettings, LunaTextSetting } from "@luna/ui";
import { configureBridge, getBridgeConfig } from "./index";

export const Settings = () => {
    const initial = getBridgeConfig();
    const [serverUrl, setServerUrl] = useState(initial.serverUrl ?? "ws://localhost:8787/ws?role=bridge");
    const [bridgeToken, setBridgeToken] = useState(initial.bridgeToken ?? "");

    return (
        <LunaSettings title="PassTheAux Bridge">
            <LunaTextSetting
                title="Server URL"
                desc="WebSocket bridge endpoint (e.g. ws://localhost:8787/ws?role=bridge)"
                value={serverUrl}
                onChange={(e: React.ChangeEvent<HTMLInputElement>) => {
                    const next = e.target.value;
                    setServerUrl(next);
                    configureBridge({ serverUrl: next });
                }}
            />
            <LunaSecureTextSetting
                title="Bridge Token"
                desc="Exact BRIDGE_TOKEN from passtheaux-server/.env"
                value={bridgeToken}
                onChange={(e: React.ChangeEvent<HTMLInputElement>) => {
                    const next = e.target.value;
                    setBridgeToken(next);
                    configureBridge({ bridgeToken: next });
                }}
            />
        </LunaSettings>
    );
};