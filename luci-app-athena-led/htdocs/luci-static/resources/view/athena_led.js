'use strict';
'require view';
'require form';
'require poll';
'require uci';
'require fs';
'require rpc';

var callServiceList = rpc.declare({
	object: 'service',
	method: 'list',
	params: ['name'],
	expect: { "": {} }
});

return view.extend({
	load: function () {
		return Promise.all([
			L.resolveDefault(fs.stat('/usr/sbin/athena-led'), null),
			uci.load('athena_led')
		]);
	},

	render: function (data) {

		// Check binary existence
		var fileExists = data[0];
		if (!fileExists) {
			return E('div', { 'class': 'alert-message error' },
				_('The athena-led binary was not found. Please download the file.'));
		}

		// Render Configuration Page
		var m, s, o;

		m = new form.Map('athena_led', _('Athena LED Ctrl'),
			_('JDCloud AX6600 LED Screen Ctrl'));


		// Status
		s = m.section(form.NamedSection, '__status__');
		s.anonymous = true;
		s.render = L.bind(function () {
			var statusEl = E('span', _('Collecting data...'));
			var container = E('div', { 'class': 'cbi-section' },
				E('p', { 'data-package': 'athena_led' }, statusEl)
			);

			callServiceList('athena_led').then(function (res) {
				var instances = (res && res.athena_led && res.athena_led.instances) || {};
				var isRunning = Object.values(instances).some(function (inst) {
					return inst.running === true;
				});

				statusEl.style.color = isRunning ? 'green' : 'red';
				statusEl.style.fontWeight = 'bold';
				statusEl.textContent = (isRunning ? '✅ ' : '❌ ') + (isRunning ? _('LED RUNNING') : _('LED NOT RUNNING'));
			}).catch(function (err) {
				statusEl.style.color = 'red';
				statusEl.textContent = '⚠️ ' + _('Error loading status');
				console.error(err);
			});

			return container;
		}, s);

		// Settings
		s = m.section(form.TypedSection, 'athena_led');
		s.anonymous = true;
		s.addremove = false;

		o = s.option(form.Flag, 'Enabled', _('Enabled'));
		o.default = '0';
		o.rmempty = false;

		var validateTime = function(section_id, value) {
			if (!/^([01][0-9]|2[0-3]):[0-5][0-9]$/.test(value))
				return _('Invalid time format, use HH:MM (00:00-23:59)');
			return true;
		};

		// 将时间输入框升级为浏览器原生时间选择控件 (HH:MM)，UCI 字段与格式保持不变
		var findTextInput = function(root) {
			if (!root || !root.querySelectorAll)
				return null;
			var inputs = root.querySelectorAll('input');
			for (var i = 0; i < inputs.length; i++) {
				if (inputs[i].type === 'text')
					return inputs[i];
			}
			var nodes = root.querySelectorAll('*');
			for (var j = 0; j < nodes.length; j++) {
				if (nodes[j].shadowRoot) {
					var hit = findTextInput(nodes[j].shadowRoot);
					if (hit)
						return hit;
				}
			}
			return null;
		};

		// LuCI 2.0 的 option.render(option_index, section_id, in_table) 返回 Promise，
		// 包装时必须原样转发所有参数并链式处理解析后的 DOM 节点
		var wrapRender = function(option, callback) {
			var originalRender = option.render.bind(option);
			option.render = function() {
				var args = Array.prototype.slice.call(arguments);
				return Promise.resolve(originalRender.apply(null, args)).then(function(node) {
					if (node)
						callback(node);
					return node;
				});
			};
		};

		var applyTimePicker = function(option, tip) {
			wrapRender(option, function(node) {
				var input = (option.input && option.input.tagName === 'INPUT') ? option.input : findTextInput(node);
				if (input) {
					input.setAttribute('type', 'time');
					input.setAttribute('step', '60');
					if (tip)
						input.setAttribute('title', tip);
				}
			});
		};

		// 定时开关与开启/关闭时间排在同一行，中间以 "-" 表示时间段；UCI 字段与 depends 逻辑不变
		var injectScheduleStyle = function() {
			if (document.getElementById('athena-led-schedule-style'))
				return;
			var style = E('style', { 'id': 'athena-led-schedule-style' });
			style.textContent = [
				'.cbi-value.athena-sched-inline:not(.hide):not(.cbi-hidden):not([hidden]) {',
				'  display: inline-flex; align-items: center; vertical-align: middle;',
				'  border: 0; padding: 0 16px 0 0; margin: 0;',
				'}',
				'.cbi-value.athena-sched-inline .cbi-value-title {',
				'  padding: 0 6px 0 0; margin: 0; font-weight: 600; white-space: nowrap;',
				'}',
				'.cbi-value.athena-sched-inline .cbi-value-field { display: inline-flex; align-items: center; }',
				'.cbi-value.athena-sched-inline .cbi-section-descr,',
				'.cbi-value.athena-sched-inline .cbi-value-description { display: none; }',
				'.cbi-value.athena-sched-time .cbi-value-title { display: none; }',
				'.cbi-value.athena-sched-inline input[type="time"] { width: 116px; }',
				'.athena-sched-sep { color: #6c757d; font-weight: 600; margin-left: 4px; }',
				'.athena-sched-note { color: #6c757d; font-size: 12px; padding: 0 0 10px; }'
			].join('\n');
			document.head.appendChild(style);
		};

		var inlineSchedule = function(option, extraClass, sep) {
			wrapRender(option, function(node) {
				if (node.classList) {
					node.classList.add('athena-sched-inline');
					if (extraClass)
						node.classList.add(extraClass);
				}
				if (sep && node.appendChild)
					node.appendChild(E('span', { 'class': 'athena-sched-sep' }, '-'));
			});
		};

		injectScheduleStyle();

		o = s.option(form.Flag, 'ScheduleEnabled', _('Scheduled On/Off'),
			_('Automatically turn the LED display on and off at the specified times'));
		o.default = '0';
		o.rmempty = false;
		inlineSchedule(o);

		o = s.option(form.Value, 'ScheduleOnTime', _('Turn On Time'),
			_('Time to turn on the LED display (HH:MM, 24-hour)'));
		o.default = '08:30';
		o.rmempty = false;
		o.placeholder = '08:30';
		o.depends('ScheduleEnabled', '1');
		o.validate = validateTime;
		applyTimePicker(o, _('Time to turn on the LED display (HH:MM, 24-hour)'));
		inlineSchedule(o, 'athena-sched-time', true);

		o = s.option(form.Value, 'ScheduleOffTime', _('Turn Off Time'),
			_('Time to turn off the LED display (HH:MM, 24-hour)'));
		o.default = '01:00';
		o.rmempty = false;
		o.placeholder = '01:00';
		o.depends('ScheduleEnabled', '1');
		o.validate = validateTime;
		applyTimePicker(o, _('Time to turn off the LED display (HH:MM, 24-hour)'));
		inlineSchedule(o, 'athena-sched-time');

		o = s.option(form.DummyValue, '_scheduleHint', '');
		o.render = function() {
			return E('div', { 'class': 'athena-sched-note' },
				_('Automatically turn the LED display on and off at the specified times'));
		};

		o = s.option(form.ListValue, 'IntervalTime', _('LED Interval Time'),
			_('Set the refresh interval of the LED screen'));
		o.default = '5';
		o.rmempty = false;
		o.value('1', '1 ' + _('Seconds'));
		o.value('2', '2 ' + _('Seconds'));
		o.value('3', '3 ' + _('Seconds'));
		o.value('4', '4 ' + _('Seconds'));
		o.value('5', '5 ' + _('Seconds'));

		o = s.option(form.ListValue, 'LightLevel', _('LED Light Level'),
			_('Set the brightness level of the LED screen'));
		o.default = '5';
		o.rmempty = false;
		o.value('0', _('Brightness Level') + ' 0');
		o.value('1', _('Brightness Level') + ' 1');
		o.value('2', _('Brightness Level') + ' 2');
		o.value('3', _('Brightness Level') + ' 3');
		o.value('4', _('Brightness Level') + ' 4');
		o.value('5', _('Brightness Level') + ' 5');
		o.value('6', _('Brightness Level') + ' 6');
		o.value('7', _('Brightness Level') + ' 7');

		o = s.option(form.MultiValue, 'SideStatusIndicator', _('Side Status Indicator'),
			_('Set the display mode of the side status indicator light'));
		o.default = '';
		o.rmempty = true;
		o.value('clock', _('Clock Indicator Light'));
		o.value('medal', _('Medal Indicator Light'));
		o.value('upload', _('Upload Indicator Light'));
		o.value('download', _('Download Indicator Light'));

		o = s.option(form.MultiValue, 'DisplayMode', _('LED Display Mode'),
			_('Set the display mode of the LED screen'));
		o.default = 'date timeBlink';
		o.rmempty = false;
		o.value('date', _('Current Date'));
		o.value('time', _('Current Time'));
		o.value('timeBlink', _('Current Time (Blinking)'));
		o.value('temp', _('Device Temperature'));
		o.value('upload', _('Upload Speed'));
		o.value('download', _('Download Speed'));
		o.value('connection', _('Connection Count'));
		o.value('nss', _('NSS Load'));
		o.value('string', _('Custom Text'));
		o.value('getByUrl', _('Remote Text'));

		o = s.option(form.Value, 'CustomText', _('Custom Text'),
			_('Set the content displayed in \'Custom Text\' mode (allowed characters: [a~z], [0~9], [+-*/=#.:：℃] )')
		);
		o.default = 'abcdefghijklmnopqrstuvwxyz0123456789+-*/=.:：℃';
		o.rmempty = false;
		o.placeholder = _('Enter your message here');

		o = s.option(form.Value, 'RemoteText', _('Remote Text'),
			_('Set the URL for retrieving text in \'Remote Text\' mode'));
		o.default = 'https://ifconfig.me';
		o.rmempty = false;
		o.placeholder = _('Enter your api url here');

		o = s.option(form.Value, 'NetworkInterface', _('Network Interface'),
			_('Set the network interface used by \'Upload Speed\' and \'Download Speed\' modes (e.g. wan, br-lan, pppoe-wan)'));
		o.default = 'wan';
		o.rmempty = false;
		o.placeholder = 'wan';

		o = s.option(form.MultiValue, 'TemperatureSensor', _('Temperature Sensor'),
			_('Select the sensor displayed in the \'Device Temperature\' mode'));
		o.default = '4';
		o.rmempty = false;
		o.value('0', _('NSS-TOP'));
		o.value('1', _('NSS'));
		o.value('2', _('WCSS-PHYA0'));
		o.value('3', _('WCSS-PHYA1'));
		o.value('4', _('CPU'));
		o.value('5', _('LPASS'));
		o.value('6', _('DDESS-TOP'));
		o.value('7', _('WiFi 5.8G'));
		o.value('8', _('WiFi 2.4G'));
		o.value('9', _('WiFi 5.2G'));

		return m.render();
	}
});