# Connect Google Drive

To use Google Drive, Arx Runa needs a **client ID** and a **client secret** that you make yourself. They tell Google which app is asking for access. Making them is free.

They belong to you and no one else. Nothing that happens to Arx Runa, or to another user's Google account, can shut off your access.

## 1. Make the client ID

1. Open Google's [setup page for personal use](https://console.cloud.google.com/auth/overview/personal). Sign in with **the Google account whose Drive you want to use**. The client ID only works for that account.
2. Let Google create a new project, or choose one you made on this page before.
3. Choose **Desktop app** as the application type.
4. Accept the terms and click **Continue**.
5. Copy the **client ID** and the **client secret**, and save both in your password manager. Google shows the whole secret only this once.

## 2. Turn on the Google Drive API

1. Open the [Google Drive API page](https://console.cloud.google.com/apis/library/drive.googleapis.com).
2. Check that the project from step 1 is chosen at the top. Google calls it `personal-mode-app` unless you gave it another name.
3. Click **Enable**.

## 3. Connect Arx Runa

1. Choose **Google Drive** as the storage, and paste the client ID and client secret. Give each vault its own **folder name**.
2. Click **Connect Google Drive**, and sign in with the same Google account in the browser.

Arx Runa saves them encrypted in your vault. You only need them again to recover the vault on a new device, or to sign in again.

## Change the login of a vault you already have

Vaults made with an older version use a login that is shared between many people, and Google is shutting it down. **Cloud Destinations** shows a warning next to them. Do steps 1 and 2, then click **Change Google login** there. Your files stay where they are.

Do the same if you lose the secret, or if the login stops working. Your files don't depend on the client ID, so a new one works just as well.

## If something goes wrong

| Problem | What to do |
|---|---|
| Google says `client_user_mismatch` | You signed in with another Google account than the one that made the client ID. |
| "Google Drive is not turned on for your client ID yet" | Do step 2. The message has a link to the right project. It can take a few minutes before it works. |
| "This vault isn't in that Google account" | Sign in with the Google account that holds the vault. |
| Google wrote that your client will be deleted | Google deletes client IDs that haven't been used for six months. Open your vault and sync to keep it. |

Google's own description is in [Quick setup for personal use](https://support.google.com/cloud/answer/15544987#personal-mode-onboarding).
