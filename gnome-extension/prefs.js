import Adw from 'gi://Adw';
import Gio from 'gi://Gio';
import {ExtensionPreferences} from 'resource:///org/gnome/Shell/Extensions/js/extensions/prefs.js';

export default class XCapPreferences extends ExtensionPreferences {
    fillPreferencesWindow(window) {
        const settings = this.getSettings();
        const page = new Adw.PreferencesPage();
        const group = new Adw.PreferencesGroup();
        const capture = new Adw.SwitchRow({
            title: 'Allow window capture',
            subtitle: 'Applications on the session bus can capture individual windows without a picker.',
        });
        settings.bind('allow-capture', capture, 'active', Gio.SettingsBindFlags.DEFAULT);
        group.add(capture);
        page.add(group);
        window.add(page);
    }
}
