declare module "@luna/ui" {
    import type React from "react";

    export const LunaSettings: React.ComponentType<{
        title?: string;
        desc?: string;
        children?: React.ReactNode;
    }>;

    export const LunaTextSetting: React.ComponentType<{
        title: string;
        desc?: string;
        value?: string;
        onChange?: (e: React.ChangeEvent<HTMLInputElement>) => void;
    }>;

    export const LunaSecureTextSetting: React.ComponentType<{
        title: string;
        desc?: string;
        value?: string;
        onChange?: (e: React.ChangeEvent<HTMLInputElement>) => void;
    }>;

    export const LunaButtonSetting: React.ComponentType<{
        title: string;
        desc?: string;
        children?: React.ReactNode;
        onClick?: () => void;
    }>;
}